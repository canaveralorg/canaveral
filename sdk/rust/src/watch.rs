use crate::{
    backoff::{retry_delay, wait_until},
    client::Call,
    generated::routes::WATCH_RESOURCES,
    transport::{invalid_frame, Frame, Socket},
    ApiError, CanaveralClient, Error, ErrorCode, EventStream,
};
use futures_util::stream;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::VecDeque, time::SystemTime};
use uuid::Uuid;

const PROTOCOL: &str = "canaveral.watch.v1";
const MAX_MESSAGE_BYTES: usize = 128 * 1024;

/// Which resources a watch follows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchScope {
    Installation,
    Organisation {
        organisation_id: Uuid,
    },
    Project {
        organisation_id: Uuid,
        project_id: Uuid,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WatchKind {
    /// The resource was created or changed. The message holds its new state.
    Upsert,
    Delete,
    /// Nothing changed up to this cursor.
    Checkpoint,
}

/// The resource that a message is about.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WatchSubject {
    /// For example `node`, `volume` or `service`.
    pub kind: String,
    pub id: Uuid,
    pub organisation_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
}

/// One message of a watch.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchMessage {
    pub kind: WatchKind,
    /// Resumes a watch after this message.
    pub cursor: String,
    /// Absent from a checkpoint.
    pub subject: Option<WatchSubject>,
    /// Compare it with the version you hold before you apply a change: after
    /// a reconnect a message can arrive again. Every upsert and delete has
    /// one; a checkpoint has none.
    pub resource_version: Option<u64>,
    /// The message as the API sent it, with the resource of an upsert under
    /// `resource`.
    pub body: Value,
}

impl WatchMessage {
    fn parse(body: Value) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            version: u32,
            #[serde(rename = "type")]
            kind: WatchKind,
            cursor: String,
            subject: Option<WatchSubject>,
            resource_version: Option<u64>,
        }
        let wire = Wire::deserialize(&body).ok()?;
        // A change that the SDK cannot read completely is a protocol error, so
        // that the cursor never moves past it.
        let change = wire.subject.is_some() && wire.resource_version.is_some();
        let complete = wire.version == 1
            && match wire.kind {
                WatchKind::Upsert => change && body["resource"].is_object(),
                WatchKind::Delete => change,
                WatchKind::Checkpoint => true,
            };
        complete.then_some(Self {
            kind: wire.kind,
            cursor: wire.cursor,
            subject: wire.subject,
            resource_version: wire.resource_version,
            body,
        })
    }
}

/// What [`CanaveralClient::watch_resources`] reports.
#[derive(Clone, Debug, PartialEq)]
pub enum WatchEvent {
    /// The view may have missed changes: read its lists again now. Every later
    /// change arrives after this event.
    Relist,
    /// The connection is up and the view follows it from here.
    Live,
    Message(WatchMessage),
    /// The connection was lost. The watch reconnects and resumes after the
    /// last message. Show the view as possibly stale until the next event.
    Reconnecting,
    /// The credentials are no longer valid. The watch ends.
    SignedOut,
    /// The account may not, or may no longer, read this scope. The watch ends.
    AccessLost,
}

impl CanaveralClient {
    /// Follow a scope across connections.
    ///
    /// Start from the `watch_cursor` of a first page, or with `None` to get
    /// [`WatchEvent::Relist`] first. The watch reconnects with backoff and
    /// resumes where it was. When its cursor has expired, it starts at the
    /// current checkpoint and then asks for a relist. It ends after
    /// [`WatchEvent::SignedOut`] or [`WatchEvent::AccessLost`], or with an error
    /// when a request is wrong or a message does not match the contract.
    ///
    /// The cursor moves past a message only when you ask for the next event,
    /// so a message is never skipped. It can arrive twice.
    pub fn watch_resources(
        &self,
        scope: WatchScope,
        cursor: Option<String>,
    ) -> EventStream<WatchEvent> {
        let follower = Follower {
            client: self.clone(),
            scope,
            relist: cursor.is_none(),
            cursor,
            delivered: None,
            socket: None,
            held: VecDeque::new(),
            ended: false,
            failures: 0,
            retry_at: None,
        };
        EventStream::new(stream::try_unfold(follower, |mut follower| async move {
            if follower.ended {
                return Ok(None);
            }
            let event = follower.next().await?;
            Ok(Some((event, follower)))
        }))
    }

    /// Follow a scope over one connection. This returns once the API accepts
    /// the connection, and the stream ends with the error that closes it.
    pub async fn watch_once(
        &self,
        scope: WatchScope,
        cursor: Option<String>,
    ) -> Result<EventStream<WatchMessage>, Error> {
        let socket = self.connect_watch(scope, cursor).await?;
        Ok(EventStream::new(stream::try_unfold(
            socket,
            |mut socket| async move {
                let message = receive(&mut socket).await?;
                Ok(Some((message, socket)))
            },
        )))
    }

    async fn connect_watch(
        &self,
        scope: WatchScope,
        cursor: Option<String>,
    ) -> Result<Socket, Error> {
        let (name, organisation_id, project_id) = match scope {
            WatchScope::Installation => ("installation", None, None),
            WatchScope::Organisation { organisation_id } => {
                ("organisation", Some(organisation_id), None)
            }
            WatchScope::Project {
                organisation_id,
                project_id,
            } => ("project", Some(organisation_id), Some(project_id)),
        };
        let query = [
            ("scope", Some(name.to_owned())),
            ("organisationId", organisation_id.map(|id| id.to_string())),
            ("projectId", project_id.map(|id| id.to_string())),
            ("cursor", cursor),
        ];
        let query = query
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        let call = Call::new(self, &WATCH_RESOURCES, &[]).query(query);
        self.connect(call, PROTOCOL, MAX_MESSAGE_BYTES).await
    }
}

async fn receive(socket: &mut Socket) -> Result<WatchMessage, Error> {
    let Frame::Text(text) = socket.receive().await? else {
        return Err(invalid_frame());
    };
    let body: Value = serde_json::from_str(&text).map_err(|_| invalid_frame())?;
    // The API sends its refusal as a frame before it closes the stream.
    if body["type"] == "problem" {
        return Err(ApiError::from_frame(&body["problem"])
            .map_or_else(invalid_frame, |error| Error::Api(Box::new(error))));
    }
    WatchMessage::parse(body).ok_or_else(invalid_frame)
}

struct Follower {
    client: CanaveralClient,
    scope: WatchScope,
    cursor: Option<String>,
    /// The view has no valid cursor, so it must be read again.
    relist: bool,
    socket: Option<Socket>,
    /// Events that a received message still has to follow.
    held: VecDeque<WatchEvent>,
    /// The cursor of the event that the caller has now.
    delivered: Option<String>,
    ended: bool,
    failures: u32,
    retry_at: Option<SystemTime>,
}

impl Follower {
    async fn next(&mut self) -> Result<WatchEvent, Error> {
        // The caller has handled the previous event when it asks for another.
        if let Some(cursor) = self.delivered.take() {
            self.cursor = Some(cursor);
        }
        if self.held.is_empty() {
            if let Some(at) = self.retry_at {
                wait_until(at).await;
                self.retry_at = None;
            }
            let connecting = self.socket.is_none();
            match self.receive().await {
                Ok(message) => {
                    self.failures = 0;
                    // The first message shows where the API started, so a list
                    // that is read from now on joins up with the stream.
                    if std::mem::take(&mut self.relist) {
                        self.held.push_back(WatchEvent::Relist);
                    }
                    if connecting {
                        self.held.push_back(WatchEvent::Live);
                    }
                    self.held.push_back(WatchEvent::Message(message));
                }
                Err(error) => return self.recover(error),
            }
        }
        let event = self.held.pop_front().expect("a received message");
        if let WatchEvent::Message(message) = &event {
            self.delivered = Some(message.cursor.clone());
        }
        Ok(event)
    }

    async fn receive(&mut self) -> Result<WatchMessage, Error> {
        let socket = match &mut self.socket {
            Some(socket) => socket,
            none => {
                let cursor = self.cursor.clone();
                none.insert(self.client.connect_watch(self.scope, cursor).await?)
            }
        };
        receive(socket).await
    }

    fn recover(&mut self, error: Error) -> Result<WatchEvent, Error> {
        self.socket = None;
        let closed = |codes: &[u16]| matches!(&error, Error::Closed { code: Some(code) } if codes.contains(code));
        let status = error.api_error().map(|error| error.status);
        if status == Some(401) || closed(&[4401]) {
            self.ended = true;
            return Ok(WatchEvent::SignedOut);
        }
        if matches!(status, Some(403 | 404)) || closed(&[4403]) {
            self.ended = true;
            return Ok(WatchEvent::AccessLost);
        }
        if error.code() == Some(&ErrorCode::CursorExpired) || closed(&[4409]) {
            self.cursor = None;
            self.relist = true;
        } else if !error.is_transient() || closed(&[1008]) {
            return Err(error);
        }
        let delay = error
            .retry_after()
            .unwrap_or_default()
            .max(retry_delay(self.failures));
        self.failures += 1;
        self.retry_at = Some(crate::backoff::after(delay));
        Ok(WatchEvent::Reconnecting)
    }
}
