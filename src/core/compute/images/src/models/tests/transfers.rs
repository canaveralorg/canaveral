use super::*;
use std::collections::VecDeque;
use std::io::{self, Cursor};
use std::ops::Range;
use std::pin::Pin as Pinned;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{oneshot, Notify};

const CUT: usize = 19;
const WAIT: Duration = Duration::from_secs(5);

struct Reply {
    response: ModelSourceResponse,
    gate: Option<oneshot::Receiver<()>>,
}

type Request = (ModelRevision, u64, Option<String>);

struct Script {
    requests: Mutex<Vec<Request>>,
    opened: Notify,
    replies: Mutex<VecDeque<Reply>>,
}

impl Script {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            opened: Notify::new(),
            replies: Mutex::new(replies.into_iter().collect()),
        })
    }

    async fn wait_for_reopen(&self) {
        tokio::time::timeout(WAIT, async {
            while self.requests.lock().unwrap().len() < 2 {
                self.opened.notified().await;
            }
        })
        .await
        .unwrap();
    }
}

impl ModelSource for Arc<Script> {
    async fn open(
        &self,
        model: &ModelRevision,
        offset: u64,
        validator: Option<&str>,
    ) -> Result<ModelSourceResponse, Error> {
        self.requests
            .lock()
            .unwrap()
            .push((model.clone(), offset, validator.map(str::to_owned)));
        self.opened.notify_one();
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted reply");
        if let Some(gate) = reply.gate {
            gate.await.map_err(|_| Error::Origin)?;
        }
        Ok(reply.response)
    }
}

struct Reset;

impl AsyncRead for Reset {
    fn poll_read(
        self: Pinned<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
    }
}

fn reply(total: u64, range: Option<Range<u64>>, bytes: &[u8], reset: bool) -> Reply {
    let tail: OriginStream = if reset {
        Box::new(Reset)
    } else {
        Box::new(tokio::io::empty())
    };
    Reply {
        response: ModelSourceResponse {
            range,
            total,
            identity_encoded: true,
            validator: Some("fixture-v1".into()),
            body: Box::new(AsyncReadExt::chain(Cursor::new(bytes.to_vec()), tail)),
        },
        gate: None,
    }
}

fn gated_reconnect(bytes: &[u8]) -> (Arc<Script>, oneshot::Sender<()>) {
    let size = bytes.len() as u64;
    let (release, gate) = oneshot::channel();
    let mut suffix = reply(size, Some(CUT as u64..size), &bytes[CUT..], false);
    suffix.gate = Some(gate);
    (
        Script::new([reply(size, None, &bytes[..CUT], true), suffix]),
        release,
    )
}

#[tokio::test]
async fn resumes_at_the_staged_offset_and_shares_progress() {
    let (_temp, root) = fixture();
    let cache = ModelCache::create(&root, Limits::default()).unwrap();
    let bytes = gguf();
    let model = revision("v1", &bytes).unwrap();
    let size = model.size();
    let (source, release) = gated_reconnect(&bytes);
    let run = |op_id, progress| {
        let (cache, model, source) = (cache.clone(), model.clone(), source.clone());
        tokio::spawn(async move {
            cache
                .acquire_from(
                    &model,
                    source,
                    op(op_id),
                    &Cancellation::default(),
                    &progress,
                )
                .await
        })
    };
    let (progress, mut observed) = watch::channel(0);
    let first = run(1, progress);
    source.wait_for_reopen().await;
    let (joined_progress, mut joined_observed) = watch::channel(0);
    let joined = run(2, joined_progress);
    for progress in [&mut observed, &mut joined_observed] {
        tokio::time::timeout(WAIT, progress.wait_for(|bytes| *bytes == CUT as u64))
            .await
            .unwrap()
            .unwrap();
    }
    let inflight = cache.cache.inspect().unwrap();
    let usage = &inflight.projects[&model.image().project];
    assert_eq!(
        (usage.transfers, usage.bytes, usage.pending_receipts),
        (1, size, 2)
    );
    assert!(inflight
        .observations
        .iter()
        .all(|item| item.state != Classification::Verified));
    release.send(()).unwrap();
    first.await.unwrap().unwrap();
    joined.await.unwrap().unwrap();
    assert_eq!(
        (*observed.borrow(), *joined_observed.borrow()),
        (size, size)
    );
    assert_eq!(
        *source.requests.lock().unwrap(),
        vec![
            (model.clone(), 0, None),
            (model.clone(), CUT as u64, Some("fixture-v1".into())),
        ]
    );
    let pin = cache
        .pin(&model, Uuid::from_u128(2), Exposure::Descriptor, op(3))
        .unwrap();
    let mut actual = Vec::new();
    pin.file().read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
}

#[tokio::test]
async fn resumes_inside_the_gguf_header_after_short_eof() {
    let (_temp, root) = fixture();
    let cache = ModelCache::create(&root, Limits::default()).unwrap();
    let bytes = gguf();
    let model = revision("v1", &bytes).unwrap();
    let size = model.size();
    let source = Script::new([
        reply(size, None, &bytes[..3], false),
        reply(size, Some(3..size), &bytes[3..], false),
    ]);
    let (progress, _) = watch::channel(0);
    cache
        .acquire_from(
            &model,
            source.clone(),
            op(1),
            &Cancellation::default(),
            &progress,
        )
        .await
        .unwrap();
    assert_eq!(
        *source.requests.lock().unwrap(),
        vec![
            (model.clone(), 0, None),
            (model.clone(), 3, Some("fixture-v1".into())),
        ]
    );
    assert_eq!(
        cache.cache.inspect().unwrap().observations[0].state,
        Classification::Verified
    );
}

#[tokio::test]
async fn refuses_a_transfer_over_quota_before_opening_the_source() {
    let (_temp, root) = fixture();
    let bytes = gguf();
    let model = revision("v1", &bytes).unwrap();
    let limits = Limits {
        per_project: crate::ProjectLimits {
            total_bytes: model.size() - 1,
            ..Default::default()
        },
        ..Limits::default()
    };
    let cache = ModelCache::create(&root, limits).unwrap();
    let source = Script::new([]);
    let (progress, _) = watch::channel(0);
    assert_eq!(
        cache
            .acquire_from(
                &model,
                source.clone(),
                op(1),
                &Cancellation::default(),
                &progress
            )
            .await,
        Err(Error::Quota)
    );
    assert!(source.requests.lock().unwrap().is_empty());
    assert!(cache.cache.inspect().unwrap().observations.is_empty());
}

#[tokio::test]
async fn refuses_bad_ranges_and_unverified_bytes() {
    let bytes = gguf();
    let model = revision("v1", &bytes).unwrap();
    let size = model.size();
    let ranged = |bytes: &[u8]| reply(size, Some(CUT as u64..size), bytes, false);
    let first = || reply(size, None, &bytes[..CUT], false);
    let mut wrong_byte = bytes[CUT..].to_vec();
    wrong_byte[0] ^= 1;
    let mut extra_byte = bytes[CUT..].to_vec();
    extra_byte.push(0);
    let mut wrong_format = bytes.clone();
    wrong_format[4] = 2;
    let wrong_model = revision("v1", &wrong_format).unwrap();
    let mut validator = ranged(&bytes[CUT..]);
    validator.response.validator = Some("fixture-v2".into());
    let mut total = ranged(&bytes[CUT..]);
    total.response.total += 1;
    let mut encoded = ranged(&bytes[CUT..]);
    encoded.response.identity_encoded = false;
    let wrong_range = reply(size, Some(CUT as u64 - 1..size), &bytes[CUT..], false);
    let ignored_range = reply(size, None, &bytes, false);
    for (model, responses, error, calls) in [
        (&model, vec![first(), wrong_range], Error::Origin, 2),
        (&model, vec![first(), total], Error::Origin, 2),
        (&model, vec![first(), ignored_range], Error::Origin, 2),
        (&model, vec![first(), validator], Error::Origin, 2),
        (&model, vec![first(), encoded], Error::Origin, 2),
        (
            &model,
            vec![first(), ranged(&wrong_byte)],
            Error::BadDigest,
            2,
        ),
        (
            &model,
            vec![first(), ranged(&extra_byte)],
            Error::Oversize,
            2,
        ),
        (
            &model,
            vec![first(), ranged(&[]), ranged(&[])],
            Error::Truncated,
            3,
        ),
        (
            &model,
            vec![reply(size, None, &bytes, true)],
            Error::Origin,
            1,
        ),
        (
            &wrong_model,
            vec![reply(size, None, &wrong_format, false)],
            Error::Invalid,
            1,
        ),
    ] {
        let (_temp, root) = fixture();
        let cache = ModelCache::create(&root, Limits::default()).unwrap();
        let source = Script::new(responses);
        let (progress, _) = watch::channel(0);
        assert_eq!(
            cache
                .acquire_from(
                    model,
                    source.clone(),
                    op(1),
                    &Cancellation::default(),
                    &progress
                )
                .await,
            Err(error)
        );
        assert_eq!(source.requests.lock().unwrap().len(), calls);
        let recovery = cache.cache.inspect().unwrap();
        assert!(recovery.projects.is_empty());
        assert!(recovery.observations.is_empty());
    }
}

#[tokio::test]
async fn reopen_obeys_cancellation_and_the_fetch_deadline() {
    for error in [Error::Cancelled, Error::TimedOut] {
        let (_temp, root) = fixture();
        let limits = Limits {
            fetch_time: Duration::from_secs(60),
            ..Limits::default()
        };
        let cache = ModelCache::create(&root, limits).unwrap();
        let bytes = gguf();
        let model = revision("v1", &bytes).unwrap();
        let (source, release) = gated_reconnect(&bytes);
        let cancellation = Cancellation::default();
        let (progress, _) = watch::channel(0);
        let run = {
            let (cache, cancellation, source) =
                (cache.clone(), cancellation.clone(), source.clone());
            tokio::spawn(async move {
                cache
                    .acquire_from(&model, source, op(1), &cancellation, &progress)
                    .await
            })
        };
        source.wait_for_reopen().await;
        if error == Error::Cancelled {
            cancellation.cancel();
        } else {
            tokio::time::pause();
            tokio::time::advance(limits.fetch_time).await;
        }
        assert_eq!(run.await.unwrap(), Err(error));
        assert!(release.is_closed());
        assert!(cache.cache.inspect().unwrap().observations.is_empty());
        if error == Error::TimedOut {
            tokio::time::resume();
        }
    }
}
