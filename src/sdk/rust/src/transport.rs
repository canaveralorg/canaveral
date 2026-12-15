//! How requests reach the API. No other module knows how bytes travel, so a
//! transport can be added here without touching an operation.

mod http;

#[cfg(feature = "testing")]
use crate::testing::{FakeApi, FakeSocket};
use crate::{ApiOrigin, ConfigError, Error, InvalidResponseError};
use std::{
    task::{Context, Poll},
    time::Duration,
};
use zeroize::Zeroizing;

/// A request below `/api/v1`, complete and ready to be sent again.
pub(crate) struct Request {
    /// Only the fake API selects its answer by it.
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub operation_id: &'static str,
    pub method: &'static str,
    pub path: String,
    pub query: Vec<(&'static str, String)>,
    pub headers: Vec<(&'static str, String)>,
    pub authorization: Option<Zeroizing<String>>,
    pub body: Option<Zeroizing<Vec<u8>>>,
}

pub(crate) struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        let matches = |(candidate, _): &&(String, String)| candidate.eq_ignore_ascii_case(name);
        self.headers
            .iter()
            .find(matches)
            .map(|(_, value)| value.as_str())
    }
}

/// No complete response arrived.
pub(crate) struct Failure {
    /// The status, if the failure came after the response headers.
    pub status: Option<u16>,
    pub retry_after: Option<String>,
    pub error: Error,
}

pub(crate) enum Upgrade {
    Socket(Socket),
    Refused(Response),
}

pub(crate) enum Transport {
    Http(http::Http),
    #[cfg(feature = "testing")]
    Fake(FakeApi),
}

impl Transport {
    pub fn http(
        origin: &ApiOrigin,
        ca_certificate: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<Self, ConfigError> {
        http::Http::new(origin, ca_certificate, timeout).map(Self::Http)
    }

    pub async fn send(
        &self,
        request: &Request,
        max_bytes: Option<usize>,
    ) -> Result<Response, Failure> {
        match self {
            Self::Http(http) => http.send(request, max_bytes).await,
            #[cfg(feature = "testing")]
            Self::Fake(api) => api.send(request, max_bytes).await,
        }
    }

    /// Open a WebSocket. An API that refuses the upgrade answers in HTTP.
    pub async fn upgrade(
        &self,
        request: &Request,
        protocol: &'static str,
        max_message_bytes: usize,
        max_bytes: Option<usize>,
    ) -> Result<Upgrade, Failure> {
        match self {
            Self::Http(http) => {
                http.upgrade(request, protocol, max_message_bytes, max_bytes)
                    .await
            }
            #[cfg(feature = "testing")]
            Self::Fake(api) => api.upgrade(request, max_message_bytes, max_bytes).await,
        }
    }
}

/// A frame that does not match the contract of its stream.
pub(crate) fn invalid_frame() -> Error {
    InvalidResponseError {
        status: 101,
        retry_after: None,
    }
    .into()
}

pub(crate) enum Frame {
    Text(String),
    Binary(Vec<u8>),
}

/// An open WebSocket. Dropping it closes the connection.
pub(crate) enum Socket {
    Http(Box<http::HttpSocket>),
    #[cfg(feature = "testing")]
    Fake(FakeSocket),
}

impl Socket {
    pub async fn send(&mut self, text: String) -> Result<(), Error> {
        match self {
            Self::Http(socket) => socket.send(text).await,
            #[cfg(feature = "testing")]
            Self::Fake(socket) => socket.send(text),
        }
    }

    /// Send one binary frame.
    pub async fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
        match self {
            Self::Http(socket) => socket.send_binary(bytes).await,
            #[cfg(feature = "testing")]
            Self::Fake(socket) => socket.send_binary(bytes),
        }
    }

    pub async fn receive(&mut self) -> Result<Frame, Error> {
        std::future::poll_fn(|context| self.poll_receive(context)).await
    }

    /// The next frame, for a reader that is itself polled.
    pub fn poll_receive(&mut self, context: &mut Context<'_>) -> Poll<Result<Frame, Error>> {
        match self {
            Self::Http(socket) => socket.poll_receive(context),
            #[cfg(feature = "testing")]
            Self::Fake(socket) => socket.poll_receive(context),
        }
    }
}
