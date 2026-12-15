use crate::{
    client::{Call, Identity},
    generated::routes::{INVOKE_CAPABILITY, STREAM_CAPABILITIES},
    transport::{invalid_frame, Frame, Socket},
    ApiError, CanaveralClient, Credentials, Error, ErrorCode, EventStream, TransportError,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::stream;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{future::Future, time::Duration};
use uuid::Uuid;

const CAPABILITY_PROTOCOL: &str = "canaveral.capability.v1";
const DISPLAY_PROTOCOL: &str = "canaveral.display.v1";
const MAX_MESSAGE_BYTES: usize = 512 * 1024;
/// The API grants and expects credit for exactly one image.
const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_WIDTH: u32 = 1280;
const MAX_HEIGHT: u32 = 1024;
/// How long to wait before asking again for output that has not arrived.
const POLL: Duration = Duration::from_millis(250);
/// A terminal read waits in the target for up to 30 seconds for output.
const OUTPUT_WAIT: Duration = Duration::from_secs(60);

/// One operation on a lease's target. `src/core/access/capabilities/guide.md` lists the
/// operations with their arguments and results.
///
/// Its `Debug` output leaves the arguments out, because they can hold a
/// secret such as a password typed into a terminal.
#[derive(Clone, PartialEq)]
pub struct CapabilityCall {
    /// The target's channel, from `get_capabilities`.
    pub channel: Uuid,
    /// For example `files.read`.
    pub operation: String,
    /// The number of an ordered mutation on this channel. Repeat a call with
    /// its original channel, number and arguments.
    pub mutation: Option<u64>,
    pub arguments: Value,
}

impl std::fmt::Debug for CapabilityCall {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("CapabilityCall")
            .field("channel", &self.channel)
            .field("operation", &self.operation)
            .field("mutation", &self.mutation)
            .field("arguments", &format_args!("[redacted]"))
            .finish()
    }
}

impl CapabilityCall {
    fn body(self) -> Value {
        let mut request = json!({
            "version": 1, "operation": self.operation, "arguments": self.arguments,
        });
        if let Some(mutation) = self.mutation {
            request["mutation"] = json!(mutation);
        }
        json!({"channel": self.channel, "request": request})
    }
}

impl CanaveralClient {
    /// Invoke a target operation. A lifecycle operation is named by its
    /// operation ID, and any other mutation by its number on the channel.
    ///
    /// `invokeCapability`: `PUT .../leases/{leaseId}/capabilities/{capabilityOperation}`
    pub fn invoke_capability(
        &self,
        organisation_id: Uuid,
        project_id: Uuid,
        request_id: Uuid,
        lease_id: Uuid,
        call: CapabilityCall,
    ) -> Call {
        // Directory creation shares the route of a file write.
        let operation = match call.operation.as_str() {
            "files.mkdir" => "files.write",
            operation => operation,
        };
        let identity = if operation.starts_with("lifecycle.") {
            Identity::Operation
        } else if call.mutation.is_some() {
            Identity::Numbered
        } else {
            Identity::Read
        };
        // Encoded, so that an operation cannot name another path.
        let segment = url::form_urlencoded::byte_serialize(operation.as_bytes()).collect();
        let ids = [organisation_id, project_id, request_id, lease_id];
        let mut params = ids.map(|id| id.to_string()).to_vec();
        params.push(segment);
        Call::new(self, &INVOKE_CAPABILITY, &params)
            .identity(identity)
            .body(call.body())
    }

    /// Reach into the target of one lease with its lease key.
    pub fn capability_session(
        &self,
        organisation_id: Uuid,
        project_id: Uuid,
        request_id: Uuid,
        lease_id: Uuid,
        lease_key: Credentials,
    ) -> CapabilitySession {
        CapabilitySession {
            client: self.with_credentials(lease_key),
            organisation_id,
            project_id,
            request_id,
            lease_id,
        }
    }
}

/// The target of one lease. It holds no connection: each stream opens its own,
/// and the API accepts four at a time for a lease.
#[derive(Clone, Debug)]
pub struct CapabilitySession {
    client: CanaveralClient,
    organisation_id: Uuid,
    project_id: Uuid,
    request_id: Uuid,
    lease_id: Uuid,
}

impl CapabilitySession {
    /// Discover the target's channel, operations and limits.
    pub fn get_capabilities(&self) -> Call<crate::types::TargetCapabilities> {
        self.client.get_capabilities(
            self.organisation_id,
            self.project_id,
            self.request_id,
            self.lease_id,
        )
    }

    /// See [`CanaveralClient::invoke_capability`].
    pub fn invoke(&self, call: CapabilityCall) -> Call {
        self.client.invoke_capability(
            self.organisation_id,
            self.project_id,
            self.request_id,
            self.lease_id,
            call,
        )
    }

    pub(crate) fn timeout(&self) -> Duration {
        self.client.shared.timeout
    }

    pub(crate) async fn open(&self, protocol: &'static str) -> Result<Socket, Error> {
        let ids = [
            self.organisation_id,
            self.project_id,
            self.request_id,
            self.lease_id,
        ];
        let params = ids.map(|id| id.to_string());
        let call = Call::new(&self.client, &STREAM_CAPABILITIES, &params);
        self.client.connect(call, protocol, MAX_MESSAGE_BYTES).await
    }

    /// Open a connection for the operations that the API serves only over
    /// WebSocket: file transfer, command inspection, and terminal reads and
    /// writes.
    pub async fn connect(&self) -> Result<CapabilityConnection, Error> {
        Ok(CapabilityConnection {
            socket: Some(self.open(CAPABILITY_PROTOCOL).await?),
            timeout: self.client.shared.timeout,
        })
    }

    /// Make one call over its own connection. The client's timeout covers
    /// both.
    pub async fn request(&self, call: CapabilityCall) -> Result<Value, Error> {
        within(self.client.shared.timeout, async {
            self.connect().await?.exchange(call).await
        })
        .await
    }

    /// Read one image of an open display view. The client's timeout covers it.
    pub async fn capture_display(&self, channel: Uuid, view: u64) -> Result<DisplayFrame, Error> {
        within(self.client.shared.timeout, async {
            let mut socket = self.subscribe(channel, view).await?;
            let image = next_image(&mut socket).await?;
            // The image is complete, so a lost goodbye changes nothing.
            let _ = socket.send(json!({"type": "close"}).to_string()).await;
            Ok(image)
        })
        .await
    }

    /// Follow an open display view. The API sends the next image only once the
    /// caller asks for it, so a slow reader skips images. Release the view
    /// with `display.close` afterwards.
    pub fn display_frames(&self, channel: Uuid, view: u64) -> EventStream<DisplayFrame> {
        let session = self.clone();
        EventStream::new(stream::try_unfold(None, move |socket| {
            let session = session.clone();
            async move {
                let mut socket = match socket {
                    Some(socket) => socket,
                    None => session.subscribe(channel, view).await?,
                };
                let image = next_image(&mut socket).await?;
                Ok(Some((image, Some(socket))))
            }
        }))
    }

    async fn subscribe(&self, channel: Uuid, view: u64) -> Result<Socket, Error> {
        let mut socket = self.open(DISPLAY_PROTOCOL).await?;
        let call = CapabilityCall {
            channel,
            operation: "display.frames".into(),
            mutation: None,
            arguments: json!({"view": view, "cursor": 0, "control": 1}),
        };
        socket.send(call.body().to_string()).await?;
        if event(&mut socket).await?["type"] != "open" {
            return Err(invalid_frame());
        }
        Ok(socket)
    }

    /// Follow the output of a terminal from a byte cursor. The stream ends
    /// after the terminal's last output. To resume after an error, start at
    /// the offset after the last output that you received.
    pub fn terminal_output(
        &self,
        channel: Uuid,
        session: u64,
        cursor: u64,
    ) -> EventStream<TerminalOutput> {
        let reader = Reader::new(self, cursor);
        EventStream::new(stream::try_unfold(reader, move |mut reader| async move {
            while !reader.ended {
                let call = CapabilityCall {
                    channel,
                    operation: "terminal.attach".into(),
                    mutation: None,
                    arguments: json!({"session": session, "cursor": reader.position}),
                };
                let output: TerminalOutput = reader.read(call).await?;
                reader.ended = output.output.eof;
                reader.position = output.output.end();
                if output.output.data.is_empty() && !reader.ended {
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                return Ok(Some((output, reader)));
            }
            Ok(None)
        }))
    }

    /// Follow a command and its output from two byte offsets. Each value holds
    /// new output or a new state, and the stream ends after the last one. The
    /// target keeps a bounded tail of the output.
    pub fn command_output(
        &self,
        channel: Uuid,
        command: u64,
        stdout: u64,
        stderr: u64,
    ) -> EventStream<CommandStatus> {
        let reader = Reader::new(self, (stdout, stderr));
        EventStream::new(stream::try_unfold(reader, move |mut reader| async move {
            while !reader.ended {
                let (stdout, stderr) = reader.position;
                let call = CapabilityCall {
                    channel,
                    operation: "commands.inspect".into(),
                    mutation: None,
                    arguments: json!({"command": command, "stdout": stdout, "stderr": stderr}),
                };
                let status: CommandStatus = reader.read(call).await?;
                let position = (status.stdout.end(), status.stderr.end());
                let progressed = position != reader.position;
                reader.position = position;
                // A command can end while output is still left to read.
                reader.ended = status.state != "running"
                    && ((status.stdout.eof && status.stderr.eof) || !progressed);
                if !progressed && !reader.ended {
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                return Ok(Some((status, reader)));
            }
            Ok(None)
        }))
    }
}

/// Reads output in pages over one connection, which opens on first use.
struct Reader<P> {
    session: CapabilitySession,
    connection: Option<CapabilityConnection>,
    position: P,
    ended: bool,
}

impl<P> Reader<P> {
    fn new(session: &CapabilitySession, position: P) -> Self {
        Self {
            session: session.clone(),
            connection: None,
            position,
            ended: false,
        }
    }

    async fn read<T: for<'de> Deserialize<'de>>(
        &mut self,
        call: CapabilityCall,
    ) -> Result<T, Error> {
        let connection = match &mut self.connection {
            Some(connection) => connection,
            none => none.insert(self.session.connect().await?),
        };
        let value = within(OUTPUT_WAIT, connection.exchange(call)).await;
        if !connection.is_usable() {
            self.connection = None;
        }
        let value = value?;
        serde_json::from_value(value).map_err(|_| invalid_frame())
    }
}

pub(crate) async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|elapsed| Err(TransportError::new(elapsed).into()))
}

/// An open capability stream. It carries one call at a time: open a second one
/// to write to a terminal while you read its output.
///
/// A reply names no call, so it belongs to the call that is waiting for it. A
/// call that did not read its whole reply, because its future was dropped, it
/// timed out or the reply was unreadable, closes the connection: a later
/// call would otherwise read that reply as its own.
pub struct CapabilityConnection {
    /// `None` once closed.
    socket: Option<Socket>,
    timeout: Duration,
}

/// Closes a connection when it is dropped, unless the call read its whole
/// reply.
struct InFlight<'a> {
    socket: &'a mut Option<Socket>,
    settled: bool,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if !self.settled {
            *self.socket = None;
        }
    }
}

impl CapabilityConnection {
    /// Make a call and wait for its result. After an error other than
    /// [`Error::Api`] the connection is closed: open another. A numbered
    /// mutation whose reply was lost may have taken effect: repeat it with its
    /// original channel, number and arguments.
    pub async fn call(&mut self, call: CapabilityCall) -> Result<Value, Error> {
        within(self.timeout, self.exchange(call)).await
    }

    /// Whether the connection can carry another call.
    pub fn is_usable(&self) -> bool {
        self.socket.is_some()
    }

    async fn exchange(&mut self, call: CapabilityCall) -> Result<Value, Error> {
        let mut flight = InFlight {
            socket: &mut self.socket,
            settled: false,
        };
        let Some(socket) = flight.socket.as_mut() else {
            return Err(Error::InvalidRequest {
                reason: "the capability connection is closed: open another",
            });
        };
        socket.send(call.body().to_string()).await?;
        let reply = match event(socket).await {
            Ok(mut frame) if frame["type"] == "result" => Ok(frame["value"].take()),
            Ok(_) => Err(invalid_frame()),
            Err(error) => Err(error),
        };
        // A result or a problem is a whole reply. Anything else leaves the
        // stream in an unknown place.
        flight.settled = matches!(reply, Ok(_) | Err(Error::Api(_)));
        reply
    }
}

impl std::fmt::Debug for CapabilityConnection {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("CapabilityConnection")
    }
}

/// Bytes from an offset in a file or an output stream.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ByteRange {
    pub offset: u64,
    #[serde(deserialize_with = "base64_bytes")]
    pub data: Vec<u8>,
    /// Nothing follows these bytes.
    pub eof: bool,
}

impl ByteRange {
    /// The offset after these bytes, where the next read starts.
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.data.len() as u64)
    }
}

fn base64_bytes<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<u8>, D::Error> {
    STANDARD
        .decode(String::deserialize(input)?)
        .map_err(serde::de::Error::custom)
}

/// Output of a terminal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct TerminalOutput {
    /// The oldest output that the target still holds.
    pub earliest: u64,
    pub output: ByteRange,
}

/// The state of a command, with new output.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct CommandStatus {
    /// `running`, `exited`, `cancelled`, `timed_out` or `failed`.
    pub state: String,
    /// Exit code of a normal exit.
    pub code: Option<i32>,
    /// The signal that ended the command.
    pub signal: Option<i32>,
    #[serde(deserialize_with = "optional_code")]
    pub failure: Option<ErrorCode>,
    pub stdout: ByteRange,
    pub stderr: ByteRange,
}

fn optional_code<'de, D: Deserializer<'de>>(input: D) -> Result<Option<ErrorCode>, D::Error> {
    Ok(Option::<String>::deserialize(input)?.map(|code| code.as_str().into()))
}

/// One complete image whose bytes match their manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayFrame {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

#[derive(Deserialize)]
struct Announcement {
    sequence: u64,
    width: u32,
    height: u32,
    mime: String,
    manifest: Manifest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    bytes: u64,
    sha256: String,
}

async fn next_image(socket: &mut Socket) -> Result<DisplayFrame, Error> {
    let credit = json!({"type": "credit", "bytes": MAX_IMAGE_BYTES});
    socket.send(credit.to_string()).await?;
    let mut announced: Option<Announcement> = None;
    let mut png = Vec::new();
    loop {
        let frame = match socket.receive().await {
            // The API explains itself before it closes a subscription.
            Err(Error::Closed { .. }) => return Err(invalid_frame()),
            frame => frame?,
        };
        let frame = match frame {
            Frame::Text(text) => parse_event(&text)?,
            Frame::Binary(bytes) => {
                let expected = announced.as_ref().ok_or_else(invalid_frame)?;
                if png.len() + bytes.len() > expected.manifest.bytes as usize {
                    return Err(invalid_frame());
                }
                png.extend_from_slice(&bytes);
                continue;
            }
        };
        match (frame["type"].as_str(), &announced) {
            (Some("resize"), None) => {}
            (Some("frame"), None) => {
                let next = Announcement::deserialize(&frame["frame"])
                    .ok()
                    .filter(|next| {
                        next.sequence != 0
                            && (1..=MAX_WIDTH).contains(&next.width)
                            && (1..=MAX_HEIGHT).contains(&next.height)
                            && next.mime == "image/png"
                    })
                    .ok_or_else(invalid_frame)?;
                if next.manifest.bytes > MAX_IMAGE_BYTES as u64 {
                    return Err(Error::ResponseTooLarge {
                        limit: MAX_IMAGE_BYTES,
                    });
                }
                announced = Some(next);
            }
            (Some("frame_end"), Some(expected)) => {
                if frame["sequence"].as_u64() != Some(expected.sequence)
                    || expected.manifest.bytes != png.len() as u64
                    || expected.manifest.sha256 != format!("{:x}", Sha256::digest(&png))
                    || !valid_png_header(&png, expected.width, expected.height)
                {
                    return Err(Error::IntegrityMismatch);
                }
                return Ok(DisplayFrame {
                    sequence: expected.sequence,
                    width: expected.width,
                    height: expected.height,
                    png,
                });
            }
            _ => return Err(invalid_frame()),
        }
    }
}

fn valid_png_header(image: &[u8], width: u32, height: u32) -> bool {
    image.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
        && image.get(16..20) == Some(width.to_be_bytes().as_slice())
        && image.get(20..24) == Some(height.to_be_bytes().as_slice())
}

async fn event(socket: &mut Socket) -> Result<Value, Error> {
    match socket.receive().await? {
        Frame::Text(text) => parse_event(&text),
        Frame::Binary(_) => Err(invalid_frame()),
    }
}

pub(crate) fn parse_event(text: &str) -> Result<Value, Error> {
    let frame: Value = serde_json::from_str(text).map_err(|_| invalid_frame())?;
    if frame["type"] == "problem" {
        return Err(ApiError::from_frame(&frame["problem"])
            .map_or_else(invalid_frame, |error| Error::Api(Box::new(error))));
    }
    Ok(frame)
}
