//! HTTP and WebSocket over the network. This is the only module that knows
//! the libraries for them, and `tools/ci/check-boundaries.mjs` keeps it that way.

use super::{invalid_frame, Failure, Frame, Request, Response, Upgrade};
use crate::{ApiOrigin, ConfigError, Error, TransportError};
use futures_util::{SinkExt, StreamExt};
use reqwest::{header, Method, RequestBuilder, StatusCode};
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    task::{Context, Poll},
    time::Duration,
};
use tokio_tungstenite::{
    tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Message, Role, WebSocketConfig},
        Error as WsError,
    },
    WebSocketStream,
};
use url::form_urlencoded;

fn sending(error: reqwest::Error) -> Failure {
    Failure {
        status: None,
        retry_after: None,
        error: io(error),
    }
}

/// The URL can hold a cursor, so it stays out of the error.
fn io(error: reqwest::Error) -> Error {
    TransportError::new(error.without_url()).into()
}

/// The loopback addresses that a cleartext `localhost` origin connects to.
fn loopback_pins(origin: &ApiOrigin) -> Vec<SocketAddr> {
    let url = origin.url();
    if url.scheme() != "http" || url.host_str() != Some("localhost") {
        return Vec::new();
    }
    let port = url.port_or_known_default().unwrap_or(80);
    vec![
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
}

pub(crate) struct Http {
    client: reqwest::Client,
    base: String,
}

impl Http {
    pub fn new(
        origin: &ApiOrigin,
        ca_certificate: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<Self, ConfigError> {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout);
        // Cleartext carries the credential, so `localhost` must reach this
        // machine, whatever a resolver or a hosts file says.
        let pins = loopback_pins(origin);
        if !pins.is_empty() {
            builder = builder.resolve_to_addrs("localhost", &pins);
        }
        if origin.is_https() {
            let pem = ca_certificate.ok_or(ConfigError::CaCertificateRequired)?;
            let root = reqwest::Certificate::from_pem(pem)
                .map_err(|_| ConfigError::InvalidCaCertificate)?;
            builder = builder.add_root_certificate(root);
        }
        Ok(Self {
            client: builder.build().map_err(|_| ConfigError::Unavailable)?,
            base: format!("{origin}/api/v1"),
        })
    }

    fn build(&self, request: &Request) -> RequestBuilder {
        let mut url = format!("{}{}", self.base, request.path);
        if !request.query.is_empty() {
            url.push('?');
            url.push_str(
                &form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(&request.query)
                    .finish(),
            );
        }
        let method = Method::from_bytes(request.method.as_bytes()).expect("a route's method");
        let mut builder = self.client.request(method, url);
        if let Some(authorization) = &request.authorization {
            let mut value =
                header::HeaderValue::from_str(authorization).expect("checked credentials");
            value.set_sensitive(true);
            builder = builder.header(header::AUTHORIZATION, value);
        }
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        if let Some(body) = &request.body {
            builder = builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_vec());
        }
        builder
    }

    pub async fn send(
        &self,
        request: &Request,
        max_bytes: Option<usize>,
    ) -> Result<Response, Failure> {
        let response = self.build(request).send().await.map_err(sending)?;
        read(response, max_bytes).await
    }

    pub async fn upgrade(
        &self,
        request: &Request,
        protocol: &'static str,
        max_message_bytes: usize,
        max_bytes: Option<usize>,
    ) -> Result<Upgrade, Failure> {
        let key = generate_key();
        let response = self
            .build(request)
            .version(reqwest::Version::HTTP_11)
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, &key)
            .header(header::SEC_WEBSOCKET_PROTOCOL, protocol)
            .send()
            .await
            .map_err(sending)?;
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            return read(response, max_bytes).await.map(Upgrade::Refused);
        }
        let header = |name| response.headers().get(name)?.to_str().ok();
        let accepted = header(header::SEC_WEBSOCKET_ACCEPT)
            == Some(derive_accept_key(key.as_bytes()).as_str())
            && header(header::SEC_WEBSOCKET_PROTOCOL) == Some(protocol)
            && header(header::UPGRADE).is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
            && header(header::CONNECTION).is_some_and(|value| {
                value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("upgrade"))
            });
        if !accepted {
            return Err(Failure {
                status: Some(101),
                retry_after: None,
                error: invalid_frame(),
            });
        }
        let connection = response.upgrade().await.map_err(sending)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(max_message_bytes))
            .max_frame_size(Some(max_message_bytes));
        let stream = WebSocketStream::from_raw_socket(connection, Role::Client, Some(config)).await;
        Ok(Upgrade::Socket(super::Socket::Http(Box::new(HttpSocket {
            stream,
            limit: max_message_bytes,
        }))))
    }
}

async fn read(
    mut response: reqwest::Response,
    max_bytes: Option<usize>,
) -> Result<Response, Failure> {
    let mut complete = Response {
        status: response.status().as_u16(),
        headers: response
            .headers()
            .iter()
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
            .collect(),
        body: Vec::new(),
    };
    loop {
        let error = match response.chunk().await {
            Ok(Some(chunk)) => {
                let size = complete.body.len() + chunk.len();
                match max_bytes.filter(|limit| size > *limit) {
                    Some(limit) => Error::ResponseTooLarge { limit },
                    None => {
                        complete.body.extend_from_slice(&chunk);
                        continue;
                    }
                }
            }
            Ok(None) => return Ok(complete),
            Err(error) => io(error),
        };
        return Err(Failure {
            status: Some(complete.status),
            retry_after: complete.header("retry-after").map(str::to_owned),
            error,
        });
    }
}

pub(crate) struct HttpSocket {
    stream: WebSocketStream<reqwest::Upgraded>,
    /// The largest message, which a longer one exceeds for good.
    limit: usize,
}

impl HttpSocket {
    pub async fn send(&mut self, text: String) -> Result<(), Error> {
        self.stream
            .send(Message::Text(text.into()))
            .await
            .map_err(|error| TransportError::new(error).into())
    }

    pub async fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
        self.stream
            .send(Message::Binary(bytes.into()))
            .await
            .map_err(|error| TransportError::new(error).into())
    }

    /// The next frame. Reading also answers the server's pings.
    pub fn poll_receive(&mut self, context: &mut Context<'_>) -> Poll<Result<Frame, Error>> {
        loop {
            let next = match self.stream.poll_next_unpin(context) {
                Poll::Ready(next) => next,
                Poll::Pending => return Poll::Pending,
            };
            return Poll::Ready(match next {
                Some(Ok(Message::Text(text))) => Ok(Frame::Text(text.as_str().to_owned())),
                Some(Ok(Message::Binary(bytes))) => Ok(Frame::Binary(bytes.into())),
                Some(Ok(Message::Close(close))) => Err(Error::Closed {
                    code: close.map(|close| close.code.into()),
                }),
                Some(Ok(_)) => continue,
                // The same message would arrive again after a reconnect.
                Some(Err(WsError::Capacity(_))) => {
                    Err(Error::ResponseTooLarge { limit: self.limit })
                }
                Some(Err(error)) => Err(TransportError::new(error).into()),
                None => Err(TransportError::ended().into()),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cleartext_localhost_reaches_only_this_machine() {
        let origin = |text: &str| ApiOrigin::new(text.parse().unwrap()).unwrap();
        let pins = loopback_pins(&origin("http://localhost:8080"));
        assert_eq!(pins.len(), 2);
        assert!(pins
            .iter()
            .all(|pin| pin.ip().is_loopback() && pin.port() == 8080));
        assert_eq!(
            loopback_pins(&origin("http://localhost"))
                .first()
                .map(SocketAddr::port),
            Some(80)
        );
        assert!(loopback_pins(&origin("http://127.0.0.1:8080")).is_empty());
        assert!(loopback_pins(&origin("https://localhost:8443")).is_empty());
    }
}
