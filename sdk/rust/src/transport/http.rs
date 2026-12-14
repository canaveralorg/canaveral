//! HTTP and WebSocket over the network. This is the only module that knows
//! the libraries for them, and `script/check_boundaries.mjs` keeps it that way.

use super::{invalid_frame, Failure, Frame, Request, Response, Upgrade};
use crate::{ApiOrigin, ConfigError, Error, TransportError};
use futures_util::{SinkExt, StreamExt};
use reqwest::{header, Method, RequestBuilder, StatusCode};
use std::time::Duration;
use tokio_tungstenite::{
    tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Message, Role, WebSocketConfig},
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
        Ok(Upgrade::Socket(super::Socket::Http(Box::new(HttpSocket(
            stream,
        )))))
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

pub(crate) struct HttpSocket(WebSocketStream<reqwest::Upgraded>);

impl HttpSocket {
    pub async fn send(&mut self, text: String) -> Result<(), Error> {
        self.0
            .send(Message::Text(text.into()))
            .await
            .map_err(|error| TransportError::new(error).into())
    }

    /// The next frame. Reading also answers the server's pings.
    pub async fn receive(&mut self) -> Result<Frame, Error> {
        loop {
            match self.0.next().await {
                Some(Ok(Message::Text(text))) => return Ok(Frame::Text(text.as_str().to_owned())),
                Some(Ok(Message::Binary(bytes))) => return Ok(Frame::Binary(bytes.into())),
                Some(Ok(Message::Close(close))) => {
                    return Err(Error::Closed {
                        code: close.map(|close| close.code.into()),
                    })
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(TransportError::new(error).into()),
                None => return Err(TransportError::ended().into()),
            }
        }
    }
}
