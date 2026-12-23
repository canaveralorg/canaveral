use super::{ModelRevision, GGUF_V3};
use crate::{Error, ImageId, Origin, OriginStream, Revision};
use futures_util::stream;
use std::future::Future;
use std::io::{self, Cursor};
use std::ops::Range;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio_util::io::StreamReader;

const MAX_REOPENS: usize = 2;
const CHUNK: u64 = 64 * 1024;

/// A preselected source for an exact release. Implementations resolve a model
/// through their own trusted configuration. `open` and its body must stop work
/// when dropped. A retry supplies the validator from the original response.
pub trait ModelSource: Send + Sync + 'static {
    fn open(
        &self,
        model: &ModelRevision,
        offset: u64,
        validator: Option<&str>,
    ) -> impl Future<Output = Result<ModelSourceResponse, Error>> + Send;
}

/// Metadata observed on the response. HTTP adapters supply `None` for a full
/// response and an exact half-open range for a validated partial response. The
/// validator, when present, must identify the byte representation. Report
/// interrupted bodies with a transport I/O error kind or a short EOF.
pub struct ModelSourceResponse {
    pub range: Option<Range<u64>>,
    pub total: u64,
    pub identity_encoded: bool,
    pub validator: Option<String>,
    pub body: OriginStream,
}

impl ModelSourceResponse {
    fn matches(&self, offset: u64, size: u64) -> bool {
        let expected = (offset != 0).then_some(offset..size);
        self.identity_encoded && self.total == size && self.range == expected
    }
}

pub(super) struct ResumingOrigin<S> {
    pub model: ModelRevision,
    pub source: Arc<S>,
}

impl<S: ModelSource> Origin for ResumingOrigin<S> {
    async fn open(&self, image: ImageId, revision: Revision) -> Result<OriginStream, Error> {
        if image != self.model.image() || revision != self.model.bytes {
            return Err(Error::Invalid);
        }
        let response = self.source.open(&self.model, 0, None).await?;
        if !response.matches(0, revision.size) {
            return Err(Error::Origin);
        }
        let transfer = Transfer {
            source: self.source.clone(),
            model: self.model.clone(),
            response,
            offset: 0,
            reopens: 0,
        };
        let chunks = stream::try_unfold(transfer, Transfer::next);
        let mut reader = StreamReader::new(Box::pin(chunks));
        let mut prefix = [0; GGUF_V3.len()];
        reader.read_exact(&mut prefix).await.map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                Error::Truncated
            } else {
                Error::Origin
            }
        })?;
        if prefix != GGUF_V3 {
            return Err(Error::Invalid);
        }
        Ok(Box::new(Cursor::new(prefix).chain(reader)))
    }
}

struct Transfer<S> {
    source: Arc<S>,
    model: ModelRevision,
    response: ModelSourceResponse,
    offset: u64,
    reopens: usize,
}

impl<S: ModelSource> Transfer<S> {
    async fn next(mut self) -> io::Result<Option<(Cursor<Vec<u8>>, Self)>> {
        let size = self.model.size();
        // Keep the EOF probe even after receiving the published length.
        let mut chunk = vec![0; CHUNK.min(size.saturating_sub(self.offset) + 1) as usize];
        loop {
            let finished = self.offset >= size || self.reopens == MAX_REOPENS;
            match self.response.body.read(&mut chunk).await {
                Ok(count) if count != 0 => {
                    chunk.truncate(count);
                    self.offset += count as u64;
                    return Ok(Some((Cursor::new(chunk), self)));
                }
                Ok(_) if finished => return Ok(None),
                Err(error) if finished || !interrupted(error.kind()) => return Err(error),
                _ => {}
            }
            drop(std::mem::replace(
                &mut self.response.body,
                Box::new(tokio::io::empty()),
            ));
            let validator = self.response.validator.as_deref();
            let response = self
                .source
                .open(&self.model, self.offset, validator)
                .await
                .map_err(io::Error::other)?;
            if !response.matches(self.offset, size) || response.validator.as_deref() != validator {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "model range or validator changed",
                ));
            }
            self.response = response;
            self.reopens += 1;
        }
    }
}

fn interrupted(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::TimedOut
            | io::ErrorKind::UnexpectedEof
    )
}
