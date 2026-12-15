//! TCP through a lease's target: `canaveral.network.v1`, a WebSocket per
//! stream. `network.tunnel` dials a port of the target, and `network.forward`
//! listens on one and hands out tickets for the connections that arrive.
//!
//! These streams have no Operation-Id, resume cursor or replay: a lost
//! stream is a lost connection, and the caller opens another.

use crate::{
    capability::{parse_event, within, CapabilitySession},
    generated::types::{
        NetworkControl, NetworkControlReject, NetworkControlVariant1, NetworkControlVariant1Type,
        NetworkEvent, NetworkOpen, NetworkOpenRequest, NetworkOpenRequestAccept,
        NetworkOpenRequestVariant1, NetworkOpenRequestVariant1Operation,
    },
    transport::{invalid_frame, Frame, Socket},
    Error,
};
use futures_util::Stream;
use std::{
    collections::VecDeque,
    fmt,
    pin::Pin,
    task::{Context, Poll},
};
use uuid::Uuid;

const NETWORK_PROTOCOL: &str = "canaveral.network.v1";
/// The most that one binary frame carries, which is also the most that one
/// credit event grants.
pub const MAX_FRAME_BYTES: usize = 32768;

impl CapabilitySession {
    /// Dial a TCP port of the target, which the API pins to its loopback
    /// address. The stream is ready when this returns. The client's timeout
    /// covers the wait.
    pub async fn network_tunnel(&self, channel: Uuid, port: u16) -> Result<NetworkStream, Error> {
        self.open_stream(
            channel,
            dial(NetworkOpenRequestVariant1Operation::NetworkTunnel, port)?,
        )
        .await
    }

    /// Listen on a TCP port of the target. Each connection to it arrives as a
    /// ticket on the returned [`NetworkListener`], which is ready when this
    /// returns. The client's timeout covers the wait.
    pub async fn network_forward(
        &self,
        channel: Uuid,
        port: u16,
    ) -> Result<NetworkListener, Error> {
        let request = dial(NetworkOpenRequestVariant1Operation::NetworkForward, port)?;
        within(self.timeout(), async {
            let mut socket = self.open_network(channel, request).await?;
            await_open(&mut socket).await?;
            Ok(NetworkListener {
                session: self.clone(),
                channel,
                socket: Some(socket),
            })
        })
        .await
    }

    async fn open_stream(
        &self,
        channel: Uuid,
        request: NetworkOpenRequest,
    ) -> Result<NetworkStream, Error> {
        within(self.timeout(), async {
            let socket = self.open_network(channel, request).await?;
            let mut stream = NetworkStream::new(socket);
            while !stream.opened {
                stream.step().await?;
            }
            Ok(stream)
        })
        .await
    }

    async fn open_network(
        &self,
        channel: Uuid,
        request: NetworkOpenRequest,
    ) -> Result<Socket, Error> {
        let mut socket = self.open(NETWORK_PROTOCOL).await?;
        let open = serde_json::to_string(&NetworkOpen { channel, request })
            .expect("a network open request is JSON");
        socket.send(open).await?;
        Ok(socket)
    }
}

fn dial(
    operation: NetworkOpenRequestVariant1Operation,
    port: u16,
) -> Result<NetworkOpenRequest, Error> {
    if port == 0 {
        return Err(Error::InvalidRequest {
            reason: "a network port is between 1 and 65535",
        });
    }
    Ok(NetworkOpenRequest::Variant1(NetworkOpenRequestVariant1 {
        operation,
        port: port.into(),
    }))
}

fn decode_event(frame: Frame) -> Result<Result<NetworkEvent, Vec<u8>>, Error> {
    match frame {
        Frame::Text(text) => {
            // A problem frame becomes an API error here.
            let value = parse_event(&text)?;
            serde_json::from_value(value)
                .map(Ok)
                .map_err(|_| invalid_frame())
        }
        Frame::Binary(bytes) => Ok(Err(bytes)),
    }
}

async fn control(socket: &mut Socket, control: &NetworkControl) -> Result<(), Error> {
    let text = serde_json::to_string(control).expect("a network control is JSON");
    socket.send(text).await
}

fn bare(kind: NetworkControlVariant1Type) -> NetworkControl {
    NetworkControl::Variant1(NetworkControlVariant1 { r#type: kind })
}

async fn await_open(socket: &mut Socket) -> Result<(), Error> {
    match decode_event(socket.receive().await?)? {
        Ok(NetworkEvent::Variant1(event)) if event.r#type.as_str() == "open" => Ok(()),
        _ => Err(invalid_frame()),
    }
}

/// One TCP connection through a lease's target. It carries one call at a
/// time. Dropping it closes the connection, which cancels the stream.
///
/// To pass data both ways, alternate: `read` while nothing is left to send,
/// and let `write` run between reads. A `write` also reads the API's events,
/// and keeps the data that arrives meanwhile for `read`.
pub struct NetworkStream {
    /// `None` once the connection is gone.
    socket: Option<Socket>,
    opened: bool,
    /// Bytes that the API still accepts.
    credit: usize,
    /// Data that arrived while `write` waited for credit.
    pending: VecDeque<Vec<u8>>,
    /// The peer sends no more.
    peer_done: bool,
    /// The API ended the stream cleanly.
    finished: bool,
    /// This side sends no more.
    half_closed: bool,
}

impl NetworkStream {
    fn new(socket: Socket) -> Self {
        Self {
            socket: Some(socket),
            opened: false,
            credit: 0,
            pending: VecDeque::new(),
            peer_done: false,
            finished: false,
            half_closed: false,
        }
    }

    /// The next bytes from the peer, at most 32768 of them, or `None` after
    /// the peer's last: it half-closed or the stream ended. Sending can
    /// continue after a half close.
    ///
    /// A close of the connection without a `close` event is
    /// [`Error::Closed`], and a problem frame is [`Error::Api`].
    pub async fn read(&mut self) -> Result<Option<Vec<u8>>, Error> {
        loop {
            if let Some(bytes) = self.pending.pop_front() {
                return Ok(Some(bytes));
            }
            if self.peer_done {
                return Ok(None);
            }
            self.step().await?;
        }
    }

    /// Send bytes in frames of 1 to 32768 bytes, each within the credit that
    /// the API announced. Waits for more credit when it is used up.
    pub async fn write(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.half_closed {
            return Err(Error::InvalidRequest {
                reason: "the stream is half closed for sending",
            });
        }
        let mut rest = data;
        while !rest.is_empty() {
            while self.credit == 0 {
                if self.finished {
                    return Err(Error::Closed { code: None });
                }
                self.step().await?;
            }
            if self.finished {
                return Err(Error::Closed { code: None });
            }
            let size = rest.len().min(self.credit).min(MAX_FRAME_BYTES);
            let (frame, after) = rest.split_at(size);
            let socket = self.socket.as_mut().ok_or(Error::Closed { code: None })?;
            socket.send_binary(frame.to_vec()).await?;
            self.credit -= size;
            rest = after;
        }
        Ok(())
    }

    /// Send no more, and tell the peer so. Reading continues.
    pub async fn half_close(&mut self) -> Result<(), Error> {
        if !self.half_closed {
            self.half_closed = true;
            let socket = self.socket.as_mut().ok_or(Error::Closed { code: None })?;
            control(socket, &bare(NetworkControlVariant1Type::HalfClose)).await?;
        }
        Ok(())
    }

    /// Cancel the stream, and with it the connection in the target.
    pub async fn close(mut self) -> Result<(), Error> {
        match self.socket.take() {
            Some(mut socket) => {
                control(&mut socket, &bare(NetworkControlVariant1Type::Close)).await
            }
            None => Ok(()),
        }
    }

    /// The send credit that is left.
    pub fn credit(&self) -> usize {
        self.credit
    }

    /// Read and apply one frame. After an error the stream is gone.
    async fn step(&mut self) -> Result<(), Error> {
        let Some(socket) = self.socket.as_mut() else {
            return Err(Error::Closed { code: None });
        };
        let frame = match socket.receive().await {
            // Only a `close` event makes the end of the connection clean.
            Err(Error::Closed { .. }) if self.finished => return Ok(()),
            frame => frame,
        };
        let outcome = frame.and_then(|frame| self.apply(frame));
        if outcome.is_err() {
            self.socket = None;
        }
        outcome
    }

    fn apply(&mut self, frame: Frame) -> Result<(), Error> {
        match decode_event(frame)? {
            Err(bytes) => {
                if !self.opened || self.peer_done || !(1..=MAX_FRAME_BYTES).contains(&bytes.len()) {
                    return Err(invalid_frame());
                }
                self.pending.push_back(bytes);
            }
            Ok(NetworkEvent::Variant1(event)) => match event.r#type.as_str() {
                "open" if !self.opened => self.opened = true,
                "half_close" if self.opened => self.peer_done = true,
                "close" if self.opened => {
                    self.peer_done = true;
                    self.finished = true;
                }
                _ => return Err(invalid_frame()),
            },
            Ok(NetworkEvent::Credit(event)) => {
                let bytes = usize::try_from(event.bytes).unwrap_or(usize::MAX);
                if !(1..=MAX_FRAME_BYTES).contains(&bytes) {
                    return Err(invalid_frame());
                }
                self.credit = self.credit.saturating_add(bytes);
            }
            Ok(NetworkEvent::Incoming(_)) => return Err(invalid_frame()),
        }
        Ok(())
    }
}

impl fmt::Debug for NetworkStream {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("NetworkStream")
    }
}

/// A listener in the target. As a [`Stream`] it yields the ticket of each
/// connection that arrives; [`NetworkListener::accept`] attaches it to a
/// stream and [`NetworkListener::reject`] refuses it. A ticket is single use
/// and valid only while this listener is open. The first error ends the
/// stream, and dropping the listener closes it.
pub struct NetworkListener {
    session: CapabilitySession,
    channel: Uuid,
    /// `None` once the stream ended.
    socket: Option<Socket>,
}

impl NetworkListener {
    /// Attach the connection of a ticket to a new stream. The client's
    /// timeout covers the wait for it to open.
    pub async fn accept(&self, ticket: Uuid) -> Result<NetworkStream, Error> {
        let request = NetworkOpenRequest::Accept(NetworkOpenRequestAccept {
            operation: "accept".into(),
            ticket,
        });
        self.session.open_stream(self.channel, request).await
    }

    /// Refuse the connection of a ticket.
    pub async fn reject(&mut self, ticket: Uuid) -> Result<(), Error> {
        let socket = self.socket.as_mut().ok_or(Error::Closed { code: None })?;
        let reject = NetworkControl::Reject(NetworkControlReject {
            ticket,
            r#type: "reject".into(),
        });
        control(socket, &reject).await
    }

    /// Close the listener. The API invalidates its tickets and waits for the
    /// target to close the listener and its connections.
    pub async fn close(mut self) -> Result<(), Error> {
        match self.socket.take() {
            Some(mut socket) => {
                control(&mut socket, &bare(NetworkControlVariant1Type::Close)).await
            }
            None => Ok(()),
        }
    }
}

impl Stream for NetworkListener {
    type Item = Result<Uuid, Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(socket) = self.socket.as_mut() else {
            return Poll::Ready(None);
        };
        let frame = match socket.poll_receive(context) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(frame) => frame,
        };
        let event = frame.and_then(decode_event);
        match event {
            Ok(Ok(NetworkEvent::Incoming(event))) => Poll::Ready(Some(Ok(event.ticket))),
            // The listener ended cleanly.
            Ok(Ok(NetworkEvent::Variant1(event))) if event.r#type.as_str() == "close" => {
                self.socket = None;
                Poll::Ready(None)
            }
            Ok(_) => {
                self.socket = None;
                Poll::Ready(Some(Err(invalid_frame())))
            }
            Err(error) => {
                self.socket = None;
                Poll::Ready(Some(Err(error)))
            }
        }
    }
}

impl fmt::Debug for NetworkListener {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("NetworkListener")
    }
}
