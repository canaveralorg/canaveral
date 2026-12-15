//! An API in memory, for the tests of programs that use the SDK (feature
//! `testing`).
//!
//! [`FakeApi`] opens no connection. Requests and streams that it answers run
//! on any executor. Only a timed wait needs a tokio context: an automatic
//! retry, a reconnecting watch, and the time limit of a capability request.

use crate::{
    transport::{Failure, Frame, Request, Response, Upgrade},
    ApiOrigin, CanaveralClient, ClientOptions, Credentials, Error, TransportError,
};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll},
};
use tokio::sync::{
    mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender},
    oneshot,
};
use uuid::Uuid;

/// Answers each operation with the replies queued for its `operationId`, in
/// order. A request without a queued reply panics.
#[derive(Clone, Default)]
pub struct FakeApi(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    replies: HashMap<String, VecDeque<Reply>>,
    requests: Vec<FakeRequest>,
}

enum Reply {
    Response(FakeResponse),
    Later(oneshot::Receiver<FakeResponse>),
    Stream(FakeSocket),
    Disconnect,
    Hang,
}

/// What the API answers.
#[derive(Clone, Debug, Default)]
pub struct FakeResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl FakeResponse {
    pub fn new(status: u16, body: Value) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body,
        }
    }

    /// A refusal with a stable code, for example `permission_denied`.
    pub fn problem(status: u16, code: &str) -> Self {
        let body = serde_json::json!({
            "type": "about:blank", "title": code, "status": status, "code": code,
        });
        Self::new(status, body)
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

/// What the client sent. It holds no credential, and its `Debug` output leaves
/// the body out, as the client's does.
#[derive(Clone, PartialEq)]
pub struct FakeRequest {
    /// The `operationId` in the API description.
    pub operation: String,
    /// The path below `/api/v1`.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// The Operation-Id header, which names a mutation.
    pub operation_id: Option<Uuid>,
    /// The If-Match header.
    pub expected_version: Option<u64>,
    /// Null when there is none.
    pub body: Value,
}

impl FakeApi {
    pub fn new() -> Self {
        Self::default()
    }

    /// A signed-out client of this API with the default options.
    pub fn client(&self) -> CanaveralClient {
        let url = "http://localhost".parse().expect("a URL");
        let origin = ApiOrigin::new(url).expect("a loopback origin");
        self.client_with(ClientOptions::new(origin, Credentials::anonymous()))
    }

    pub fn client_with(&self, options: ClientOptions) -> CanaveralClient {
        CanaveralClient::with_fake(options, self.clone())
    }

    /// Queue a reply to an operation.
    pub fn reply(&self, operation: &str, response: FakeResponse) {
        self.queue(operation, Reply::Response(response));
    }

    /// Accept the next stream of an operation.
    pub fn accept(&self, operation: &str) -> FakeStream {
        let (to_client, from_api) = unbounded_channel();
        let (to_api, from_client) = unbounded_channel();
        self.queue(
            operation,
            Reply::Stream(FakeSocket {
                to_api,
                from_api,
                limit: usize::MAX,
            }),
        );
        FakeStream {
            to_client,
            from_client,
        }
    }

    /// Accept the next network stream or listener on a lease's capability
    /// stream. Its events are scripted with the methods of
    /// [`FakeNetworkStream`].
    pub fn accept_network(&self) -> FakeNetworkStream {
        FakeNetworkStream(self.accept("streamCapabilities"))
    }

    /// Answer the next request of an operation when the test says so.
    pub fn reply_later(&self, operation: &str) -> FakeReply {
        let (sender, receiver) = oneshot::channel();
        self.queue(operation, Reply::Later(receiver));
        FakeReply(sender)
    }

    /// Take the next request of an operation and lose its answer.
    pub fn disconnect(&self, operation: &str) {
        self.queue(operation, Reply::Disconnect);
    }

    /// Take the next request of an operation and never answer it.
    pub fn hang(&self, operation: &str) {
        self.queue(operation, Reply::Hang);
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<FakeRequest> {
        self.state().requests.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn queue(&self, operation: &str, reply: Reply) {
        let mut state = self.state();
        let replies = state.replies.entry(operation.to_owned()).or_default();
        replies.push_back(reply);
    }

    async fn answer(&self, request: &Request) -> Result<Reply, Failure> {
        let reply = {
            let mut state = self.state();
            state.requests.push(FakeRequest::from(request));
            state
                .replies
                .get_mut(request.operation_id)
                .and_then(VecDeque::pop_front)
        };
        match reply {
            None => panic!("no reply is queued for {}", request.operation_id),
            Some(Reply::Hang) => std::future::pending().await,
            Some(Reply::Later(answer)) => match answer.await {
                Ok(response) => Ok(Reply::Response(response)),
                Err(_) => std::future::pending().await,
            },
            Some(Reply::Disconnect) => Err(Failure {
                status: None,
                retry_after: None,
                error: TransportError::ended().into(),
            }),
            Some(reply) => Ok(reply),
        }
    }

    pub(crate) async fn send(
        &self,
        request: &Request,
        max_bytes: Option<usize>,
    ) -> Result<Response, Failure> {
        let Reply::Response(reply) = self.answer(request).await? else {
            panic!("the reply to {} is a stream", request.operation_id);
        };
        limited(Response::from(reply), max_bytes)
    }

    /// Applies the limits of the real transport: of a refusal's body and of
    /// each message.
    pub(crate) async fn upgrade(
        &self,
        request: &Request,
        max_message_bytes: usize,
        max_bytes: Option<usize>,
    ) -> Result<Upgrade, Failure> {
        Ok(match self.answer(request).await? {
            Reply::Stream(mut socket) => {
                socket.limit = max_message_bytes;
                Upgrade::Socket(crate::transport::Socket::Fake(socket))
            }
            Reply::Response(response) => Upgrade::Refused(limited(response.into(), max_bytes)?),
            Reply::Disconnect | Reply::Hang | Reply::Later(_) => unreachable!("answered above"),
        })
    }
}

/// A response within the client's limit, as the real transport reads it.
fn limited(response: Response, max_bytes: Option<usize>) -> Result<Response, Failure> {
    match max_bytes.filter(|limit| response.body.len() > *limit) {
        None => Ok(response),
        Some(limit) => Err(Failure {
            status: Some(response.status),
            retry_after: None,
            error: Error::ResponseTooLarge { limit },
        }),
    }
}

impl fmt::Debug for FakeApi {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("FakeApi")
    }
}

impl fmt::Debug for FakeRequest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("FakeRequest")
            .field("operation", &self.operation)
            .field("path", &self.path)
            .field("operation_id", &self.operation_id)
            .field("expected_version", &self.expected_version)
            .finish_non_exhaustive()
    }
}

impl From<&Request> for FakeRequest {
    fn from(request: &Request) -> Self {
        let header = |name| {
            let mut headers = request.headers.iter();
            headers
                .find(|header| header.0 == name)
                .map(|(_, value)| value.as_str())
        };
        Self {
            operation: request.operation_id.to_owned(),
            path: request.path.clone(),
            query: request
                .query
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
            operation_id: header("Operation-Id").and_then(|id| id.parse().ok()),
            expected_version: header("If-Match")
                .and_then(|version| version.trim_matches('"').parse().ok()),
            body: request
                .body
                .as_ref()
                .and_then(|body| serde_json::from_slice(body).ok())
                .unwrap_or_default(),
        }
    }
}

impl From<FakeResponse> for Response {
    fn from(response: FakeResponse) -> Self {
        Self {
            status: response.status,
            headers: response.headers,
            body: if response.body.is_null() {
                Vec::new()
            } else {
                response.body.to_string().into_bytes()
            },
        }
    }
}

/// An answer that the test sends when it chooses. Dropping it leaves the
/// request waiting.
#[derive(Debug)]
pub struct FakeReply(oneshot::Sender<FakeResponse>);

impl FakeReply {
    pub fn send(self, response: FakeResponse) {
        let _ = self.0.send(response);
    }
}

/// The API's end of an accepted stream.
#[derive(Debug)]
pub struct FakeStream {
    to_client: UnboundedSender<Result<Frame, Error>>,
    from_client: UnboundedReceiver<Sent>,
}

/// A message of the client.
#[derive(Debug)]
enum Sent {
    Text(Value),
    Binary(Vec<u8>),
}

impl FakeStream {
    pub fn send(&self, frame: Value) {
        let _ = self.to_client.send(Ok(Frame::Text(frame.to_string())));
    }

    pub fn send_binary(&self, bytes: Vec<u8>) {
        let _ = self.to_client.send(Ok(Frame::Binary(bytes)));
    }

    /// Close with a WebSocket close code. Dropping this end loses the
    /// connection instead.
    pub fn close(&self, code: u16) {
        let _ = self.to_client.send(Err(Error::Closed { code: Some(code) }));
    }

    /// The client's next text message if it has sent one, without waiting.
    /// A binary message in its place panics.
    pub fn try_receive(&mut self) -> Option<Value> {
        self.from_client.try_recv().ok().map(text)
    }

    /// The client's next text message, or `None` after it closed the stream.
    /// A binary message in its place panics.
    pub async fn receive(&mut self) -> Option<Value> {
        self.from_client.recv().await.map(text)
    }

    /// The client's next binary message, or `None` after it closed the
    /// stream. A text message in its place panics.
    pub async fn receive_binary(&mut self) -> Option<Vec<u8>> {
        match self.from_client.recv().await? {
            Sent::Binary(bytes) => Some(bytes),
            Sent::Text(frame) => panic!("expected a binary message, got {frame}"),
        }
    }
}

fn text(sent: Sent) -> Value {
    match sent {
        Sent::Text(frame) => frame,
        Sent::Binary(bytes) => panic!("expected a text message, got {} bytes", bytes.len()),
    }
}

/// The API's end of an accepted `canaveral.network.v1` stream: a
/// [`FakeStream`] with the events of that protocol.
#[derive(Debug)]
pub struct FakeNetworkStream(FakeStream);

impl FakeNetworkStream {
    /// The stream is ready.
    pub fn open(&self) {
        self.0.send(serde_json::json!({"type": "open"}));
    }

    /// Grant the client room to send this many more bytes.
    pub fn credit(&self, bytes: u32) {
        self.0
            .send(serde_json::json!({"type": "credit", "bytes": bytes}));
    }

    /// A connection arrived at a forwarded port.
    pub fn incoming(&self, ticket: Uuid) {
        self.0
            .send(serde_json::json!({"type": "incoming", "ticket": ticket}));
    }

    /// The peer sends no more.
    pub fn half_close(&self) {
        self.0.send(serde_json::json!({"type": "half_close"}));
    }

    /// The stream ended cleanly. Follow it with [`FakeNetworkStream::close`].
    pub fn finished(&self) {
        self.0.send(serde_json::json!({"type": "close"}));
    }

    /// Explain an abnormal end, as the API does before it closes.
    pub fn problem(&self, status: u16, code: &str) {
        let problem = serde_json::json!({
            "type": "about:blank", "title": code, "status": status, "code": code,
        });
        self.0
            .send(serde_json::json!({"type": "problem", "problem": problem}));
    }

    pub fn send(&self, frame: Value) {
        self.0.send(frame);
    }

    pub fn send_binary(&self, bytes: Vec<u8>) {
        self.0.send_binary(bytes);
    }

    /// Close with a WebSocket close code.
    pub fn close(&self, code: u16) {
        self.0.close(code);
    }

    /// The client's first message, or a later control.
    pub async fn receive(&mut self) -> Option<Value> {
        self.0.receive().await
    }

    pub async fn receive_binary(&mut self) -> Option<Vec<u8>> {
        self.0.receive_binary().await
    }

    pub fn try_receive(&mut self) -> Option<Value> {
        self.0.try_receive()
    }
}

pub(crate) struct FakeSocket {
    to_api: UnboundedSender<Sent>,
    from_api: UnboundedReceiver<Result<Frame, Error>>,
    /// The largest message, as the client configures the real transport.
    limit: usize,
}

impl FakeSocket {
    pub fn send(&mut self, text: String) -> Result<(), Error> {
        let frame = serde_json::from_str(&text).expect("the SDK sends JSON");
        self.to_api
            .send(Sent::Text(frame))
            .map_err(|_| TransportError::ended().into())
    }

    pub fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
        self.to_api
            .send(Sent::Binary(bytes))
            .map_err(|_| TransportError::ended().into())
    }

    pub fn poll_receive(&mut self, context: &mut Context<'_>) -> Poll<Result<Frame, Error>> {
        let frame = match self.from_api.poll_recv(context) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(None) => return Poll::Ready(Err(TransportError::ended().into())),
            Poll::Ready(Some(frame)) => frame,
        };
        Poll::Ready(frame.and_then(|frame| {
            let size = match &frame {
                Frame::Text(text) => text.len(),
                Frame::Binary(bytes) => bytes.len(),
            };
            if size > self.limit {
                return Err(Error::ResponseTooLarge { limit: self.limit });
            }
            Ok(frame)
        }))
    }
}
