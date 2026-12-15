use crate::{
    mutation::{self, Progress},
    secret::Body as Secret,
    transport::{Request, Response, Socket, Transport, Upgrade},
    ApiError, Credentials, Decoded, Error, InvalidResponseError, Problem, Route, Url,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::{
    fmt,
    future::{Future, IntoFuture},
    marker::PhantomData,
    net::IpAddr,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

/// The address of an installation's API, without the `/api/v1` path: an HTTPS
/// origin or a loopback HTTP origin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApiOrigin(Url);

impl ApiOrigin {
    pub fn new(url: Url) -> Result<Self, ConfigError> {
        let loopback = url.host_str().is_some_and(|host| {
            matches!(host, "localhost" | "[::1]")
                || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        });
        if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
            || url.path() != "/"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(ConfigError::InvalidOrigin);
        }
        Ok(Self(url))
    }

    pub(crate) fn url(&self) -> &Url {
        &self.0
    }

    /// An HTTPS origin needs [`ClientOptions::ca_certificate`].
    pub fn is_https(&self) -> bool {
        self.0.scheme() == "https"
    }
}

impl fmt::Display for ApiOrigin {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0.origin().ascii_serialization())
    }
}

/// Why a client could not be created.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigError {
    InvalidOrigin,
    CaCertificateRequired,
    InvalidCaCertificate,
    /// The TLS library refused its configuration.
    Unavailable,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::InvalidOrigin => "API address must be an HTTPS origin or a loopback HTTP origin",
            Self::CaCertificateRequired => "HTTPS requires a CA certificate",
            Self::InvalidCaCertificate => "invalid HTTPS CA certificate",
            Self::Unavailable => "could not configure the HTTPS client",
        })
    }
}

impl std::error::Error for ConfigError {}

/// How a [`CanaveralClient`] reaches an installation.
#[derive(Clone, Debug)]
pub struct ClientOptions {
    pub origin: ApiOrigin,
    pub credentials: Credentials,
    /// The PEM certificate authority to trust for HTTPS. No other authority is
    /// trusted, including those of the system.
    pub ca_certificate: Option<Vec<u8>>,
    /// Limit of one HTTP exchange or one request on a capability stream.
    /// Defaults to 30 seconds.
    pub timeout: Duration,
    /// Limit of a response body. Defaults to none.
    pub max_response_bytes: Option<usize>,
    /// Automatic retries of a read that the API answered with
    /// `request_timeout`. Defaults to one.
    pub read_retries: u32,
    /// Automatic retries of a replayable mutation whose outcome is unknown.
    /// Defaults to one.
    pub mutation_retries: u32,
}

impl ClientOptions {
    pub fn new(origin: ApiOrigin, credentials: Credentials) -> Self {
        Self {
            origin,
            credentials,
            ca_certificate: None,
            timeout: Duration::from_secs(30),
            max_response_bytes: None,
            read_retries: 1,
            mutation_retries: 1,
        }
    }
}

pub(crate) struct Shared {
    origin: ApiOrigin,
    pub transport: Transport,
    pub timeout: Duration,
    pub max_response_bytes: Option<usize>,
    pub read_retries: u32,
    pub mutation_retries: u32,
}

/// The client of one installation. Clones are cheap and share their
/// connections. It starts no task and no runtime and never blocks a thread:
/// poll its futures and streams inside a tokio context of your own.
#[derive(Clone)]
pub struct CanaveralClient {
    pub(crate) shared: Arc<Shared>,
    pub(crate) credentials: Credentials,
}

impl fmt::Debug for CanaveralClient {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("CanaveralClient")
            .field("origin", &self.shared.origin)
            .field("credentials", &self.credentials)
            .finish_non_exhaustive()
    }
}

impl CanaveralClient {
    pub fn new(options: ClientOptions) -> Result<Self, ConfigError> {
        let transport = Transport::http(
            &options.origin,
            options.ca_certificate.as_deref(),
            options.timeout,
        )?;
        Ok(Self::with_transport(options, transport))
    }

    #[cfg(feature = "testing")]
    pub(crate) fn with_fake(options: ClientOptions, api: crate::testing::FakeApi) -> Self {
        Self::with_transport(options, Transport::Fake(api))
    }

    fn with_transport(options: ClientOptions, transport: Transport) -> Self {
        Self {
            shared: Arc::new(Shared {
                origin: options.origin,
                transport,
                timeout: options.timeout,
                max_response_bytes: options.max_response_bytes,
                read_retries: options.read_retries,
                mutation_retries: options.mutation_retries,
            }),
            credentials: options.credentials,
        }
    }

    pub fn origin(&self) -> &ApiOrigin {
        &self.shared.origin
    }

    /// The same client with other credentials, for example after sign-in.
    pub fn with_credentials(&self, credentials: Credentials) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            credentials,
        }
    }

    /// Open a WebSocket on a GET route.
    pub(crate) async fn connect(
        &self,
        call: Call,
        protocol: &'static str,
        max_message_bytes: usize,
    ) -> Result<Socket, Error> {
        let request = call.request();
        let limit = self.shared.max_response_bytes;
        let transport = &self.shared.transport;
        match transport
            .upgrade(&request, protocol, max_message_bytes, limit)
            .await
        {
            Ok(Upgrade::Socket(socket)) => Ok(socket),
            Ok(Upgrade::Refused(response)) => Err(match interpret(response) {
                Err(error) => error,
                // Only a 101 answers an upgrade.
                Ok(response) => invalid(response.status, None),
            }),
            Err(failure) => Err(failure.error),
        }
    }
}

/// What makes sending a call twice safe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Identity {
    /// The call changes nothing.
    Read,
    /// The Operation-Id header names the change.
    Operation,
    /// A capability request numbers the change in its body.
    Numbered,
}

/// One prepared request. Await it, or call [`Call::send`].
///
/// `R` is the type of a successful response body, which
/// [`ApiResponse::value`] reads. A generated method names it; `()` means
/// that the operation answers without a body, and [`serde_json::Value`]
/// that the contract names no type. [`Call::untyped`] forgets it, for code
/// that keeps calls of several operations together.
///
/// A mutation is one operation, and a clone of its call is the same operation.
/// Keep a clone if your task can be cancelled: dropping the future ends only
/// the wait, and the API may still carry out the request. Sending the clone
/// then repeats the operation ID, preconditions and body, so it returns the
/// outcome instead of making the change twice.
#[must_use = "a call does nothing until it is awaited"]
pub struct Call<R = Value> {
    pub(crate) client: CanaveralClient,
    route: &'static Route,
    path: String,
    query: Vec<(&'static str, String)>,
    body: Option<Arc<Secret>>,
    version: Option<u64>,
    operation_id: Uuid,
    identity: Identity,
    progress: Arc<Mutex<Progress>>,
    response: PhantomData<fn() -> R>,
}

/// A clone is the same operation; see [`Call`].
impl<R> Clone for Call<R> {
    fn clone(&self) -> Self {
        Self {
            client: self.client.clone(),
            route: self.route,
            path: self.path.clone(),
            query: self.query.clone(),
            body: self.body.clone(),
            version: self.version,
            operation_id: self.operation_id,
            identity: self.identity,
            progress: Arc::clone(&self.progress),
            response: PhantomData,
        }
    }
}

/// A request body of type `T`, as JSON. A generated method takes
/// `impl Into<Body<T>>`, so pass the generated type itself, or
/// [`Body::raw`] to send JSON as it is: an edit that starts from a
/// response's raw JSON keeps the fields that this version of the SDK does not
/// know. Its `Debug` output leaves the body out and its memory is cleared
/// when it is dropped, because a body can hold a password.
pub struct Body<T> {
    json: Secret,
    body: PhantomData<fn(T)>,
}

impl<T> Body<T> {
    /// Send this JSON as it is, without checking it against `T`.
    pub fn raw(json: Value) -> Self {
        Self {
            json: Secret(json),
            body: PhantomData,
        }
    }

    /// The JSON that is sent.
    pub fn json(&self) -> &Value {
        &self.json.0
    }
}

impl<T: Serialize> From<T> for Body<T> {
    /// # Panics
    ///
    /// If `T` cannot be written as JSON, which no generated type does.
    fn from(body: T) -> Self {
        Self::raw(serde_json::to_value(body).expect("a request body is JSON"))
    }
}

impl<T> fmt::Debug for Body<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("Body([redacted])")
    }
}

impl Call {
    pub(crate) fn new(client: &CanaveralClient, route: &'static Route, params: &[String]) -> Self {
        Self::typed_new(client, route, params)
    }
}

impl<R> Call<R> {
    /// A call whose response is read into `R`. The generated methods use it.
    pub(crate) fn typed_new(
        client: &CanaveralClient,
        route: &'static Route,
        params: &[String],
    ) -> Self {
        let mut params = params.iter();
        let mut path = String::with_capacity(route.path.len());
        for segment in route.path.split('/').skip(1) {
            path.push('/');
            path.push_str(if segment.starts_with('{') {
                params.next().expect("a value for each path parameter")
            } else {
                segment
            });
        }
        debug_assert!(params.next().is_none());
        Self {
            client: client.clone(),
            route,
            path,
            query: Vec::new(),
            body: None,
            version: None,
            operation_id: Uuid::new_v4(),
            identity: if route.method == "GET" {
                Identity::Read
            } else {
                Identity::Operation
            },
            progress: Arc::default(),
            response: PhantomData,
        }
    }

    /// The same call, with its response body left as JSON. It keeps the
    /// operation ID, the body, the credentials and what earlier sends showed.
    pub fn untyped(self) -> Call {
        Call {
            client: self.client,
            route: self.route,
            path: self.path,
            query: self.query,
            body: self.body,
            version: self.version,
            operation_id: self.operation_id,
            identity: self.identity,
            progress: self.progress,
            response: PhantomData,
        }
    }

    pub(crate) fn version(mut self, version: u64) -> Self {
        self.version = Some(version);
        self
    }

    pub(crate) fn query(mut self, query: Vec<(&'static str, String)>) -> Self {
        self.query = query;
        self
    }

    pub(crate) fn body(self, body: Value) -> Self {
        self.typed_body(Body::<Value>::raw(body))
    }

    pub(crate) fn typed_body<T>(mut self, body: Body<T>) -> Self {
        self.body = Some(Arc::new(body.json));
        self
    }

    pub(crate) fn identity(mut self, identity: Identity) -> Self {
        self.identity = identity;
        self
    }

    /// Name a mutation yourself, so that another process or a later run can
    /// replay it. Reuse the ID only for the same intent. A read ignores it.
    /// Naming the ID that the call already has keeps what its earlier sends
    /// showed.
    pub fn operation_id(mut self, id: Uuid) -> Self {
        if id != self.operation_id {
            self.operation_id = id;
            self.progress = Arc::default();
        }
        self
    }

    /// Authenticate this call differently from its client.
    pub fn credentials(mut self, credentials: Credentials) -> Self {
        self.client.credentials = credentials;
        self
    }

    pub fn route(&self) -> &'static Route {
        self.route
    }

    /// The path below `/api/v1`, without the query.
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn json_body(&self) -> Option<&Value> {
        self.body.as_ref().map(|body| &body.0)
    }

    /// The resource version that the call expects.
    pub fn expected_version(&self) -> Option<u64> {
        self.version
    }

    /// The Operation-Id header that the call sends.
    pub(crate) fn sent_operation_id(&self) -> Option<Uuid> {
        (self.identity == Identity::Operation).then_some(self.operation_id)
    }

    /// Whether an earlier send of this call, or of a clone, may have changed
    /// something. It stays true after a success.
    pub fn may_have_committed(&self) -> bool {
        self.progress().may_have_committed()
    }

    pub(crate) fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The other mutations return or revoke a credential, so the daemon keeps
    /// no receipt that it could replay.
    pub(crate) fn replayable(&self) -> bool {
        !["signIn", "redeemSetup", "signOut"].contains(&self.route.operation_id)
    }

    pub(crate) fn request(&self) -> Request {
        let mut headers = Vec::new();
        if let Some(id) = self.sent_operation_id() {
            headers.push(("Operation-Id", id.to_string()));
        }
        if let Some(version) = self.version {
            headers.push(("If-Match", format!("\"{version}\"")));
        }
        Request {
            operation_id: self.route.operation_id,
            method: self.route.method,
            path: self.path.clone(),
            query: self.query.clone(),
            headers,
            authorization: self.client.credentials.authorization(),
            body: self
                .json_body()
                .map(|body| Zeroizing::new(body.to_string().into_bytes())),
        }
    }

    /// Send the call.
    pub async fn send(self) -> Result<ApiResponse<R>, Error> {
        let call = self.untyped();
        let response = if call.identity == Identity::Read {
            mutation::read(&call).await
        } else {
            mutation::send(&call).await
        };
        response.map(ApiResponse::typed)
    }
}

/// The body stays out, because it can hold a credential.
impl<R> fmt::Debug for Call<R> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Call")
            .field("operation", &self.route.operation_id)
            .field("path", &self.path)
            .field("operation_id", &self.sent_operation_id())
            .field("expected_version", &self.version)
            .finish_non_exhaustive()
    }
}

impl<R: 'static> IntoFuture for Call<R> {
    type Output = Result<ApiResponse<R>, Error>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

/// A successful response. `R` is the type of its body; see [`Call`].
pub struct ApiResponse<R = Value> {
    pub status: u16,
    /// The body as the API sent it, including fields that this version of the
    /// SDK does not know. Null when the response has no body.
    pub data: Value,
    /// The resource version, from the ETag. Pass it to an edit or deletion.
    pub version: Option<u64>,
    /// The installation clock that `expires_at` and deadlines refer to.
    pub logical_time: Option<u64>,
    pub expires_at: Option<u64>,
    pub remaining_seconds: Option<u64>,
    body: PhantomData<fn() -> R>,
}

impl<R> Clone for ApiResponse<R> {
    fn clone(&self) -> Self {
        Self {
            status: self.status,
            data: self.data.clone(),
            version: self.version,
            logical_time: self.logical_time,
            expires_at: self.expires_at,
            remaining_seconds: self.remaining_seconds,
            body: PhantomData,
        }
    }
}

impl<R> PartialEq for ApiResponse<R> {
    fn eq(&self, other: &Self) -> bool {
        self.status == other.status
            && self.data == other.data
            && self.version == other.version
            && self.logical_time == other.logical_time
            && self.expires_at == other.expires_at
            && self.remaining_seconds == other.remaining_seconds
    }
}

/// The body stays out, because it can hold a new credential.
impl<R> fmt::Debug for ApiResponse<R> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("ApiResponse")
            .field("status", &self.status)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl<R> ApiResponse<R> {
    /// The same response, read as `S`.
    pub(crate) fn typed<S>(self) -> ApiResponse<S> {
        ApiResponse {
            status: self.status,
            data: self.data,
            version: self.version,
            logical_time: self.logical_time,
            expires_at: self.expires_at,
            remaining_seconds: self.remaining_seconds,
            body: PhantomData,
        }
    }

    /// The same response, with its body left as JSON.
    pub fn untyped(self) -> ApiResponse {
        self.typed()
    }

    /// The body as the API sent it, including fields that this version of the
    /// SDK does not know. Start an edit from it to keep them.
    pub fn json(&self) -> &Value {
        &self.data
    }

    /// Read the body into your own type. A field that the type does not declare
    /// is lost, so start an edit from `data` instead.
    pub fn decode<T: DeserializeOwned>(self) -> Result<T, Error> {
        serde_json::from_value(self.data).map_err(|_| invalid(self.status, None))
    }

    /// Read the body into your own type, and name the fields that the type
    /// does not declare. Refuse to save an edit over a resource with unknown
    /// fields, or start the edit from `data`.
    pub fn decode_checked<T: DeserializeOwned>(&self) -> Result<Decoded<T>, Error> {
        Decoded::from_json(&self.data).map_err(|_| invalid(self.status, None))
    }
}

impl<R: DeserializeOwned> ApiResponse<R> {
    /// Read the body into the operation's type, and name the fields that the
    /// type does not declare. A field that the type does not declare is not
    /// kept in `value`; edit from [`ApiResponse::json`] to keep it.
    pub fn value(&self) -> Result<Decoded<R>, Error> {
        self.decode_checked()
    }
}

fn invalid(status: u16, retry_after: Option<String>) -> Error {
    InvalidResponseError {
        status,
        retry_after,
    }
    .into()
}

pub(crate) fn interpret(response: Response) -> Result<ApiResponse, Error> {
    let status = response.status;
    let number = |name| response.header(name)?.parse().ok();
    let version = response
        .header("etag")
        .and_then(|etag| etag.strip_prefix('"')?.strip_suffix('"')?.parse().ok());
    if (200..300).contains(&status) {
        let data = if response.body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&response.body).map_err(|_| invalid(status, None))?
        };
        return Ok(ApiResponse {
            status,
            data,
            version,
            logical_time: number("canaveral-logical-time"),
            expires_at: number("canaveral-expires-at"),
            remaining_seconds: number("canaveral-remaining-seconds"),
            body: PhantomData,
        });
    }
    let retry_after = response.header("retry-after").map(str::to_owned);
    let problem = serde_json::from_slice(&response.body)
        .ok()
        .and_then(|body| Problem::parse(&body));
    Err(match problem {
        None => invalid(status, retry_after),
        Some(problem) => Error::Api(Box::new(ApiError {
            status,
            problem,
            retry_after,
            version,
            leader: response
                .header("canaveral-leader")
                .and_then(|address| address.parse().ok()),
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_https_or_loopback_http() {
        let origin = |text: &str| ApiOrigin::new(text.parse().unwrap());
        for good in [
            "https://canaveral.example",
            "https://canaveral.example:8443/",
            "http://127.0.0.1:8080",
            "http://127.9.9.9:8080",
            "http://localhost:8080",
            "http://[::1]:8080",
        ] {
            assert!(origin(good).is_ok(), "{good}");
        }
        for bad in [
            "http://canaveral.example",
            "http://192.0.2.1:8080",
            "ftp://127.0.0.1",
            "https://canaveral.example/api/v1",
            "https://user@canaveral.example",
            "https://:secret@canaveral.example",
            "https://canaveral.example/?a=b",
            "https://canaveral.example/#a",
        ] {
            assert_eq!(origin(bad), Err(ConfigError::InvalidOrigin), "{bad}");
        }
        assert_eq!(
            origin("https://canaveral.example:8443/")
                .unwrap()
                .to_string(),
            "https://canaveral.example:8443"
        );
    }

    #[test]
    fn https_trusts_only_the_given_authority() {
        let origin = ApiOrigin::new("https://canaveral.example".parse().unwrap()).unwrap();
        let mut options = ClientOptions::new(origin, Credentials::anonymous());
        let error = |options: &ClientOptions| CanaveralClient::new(options.clone()).unwrap_err();
        assert_eq!(error(&options), ConfigError::CaCertificateRequired);
        options.ca_certificate =
            Some(b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_vec());
        assert!(matches!(
            error(&options),
            ConfigError::InvalidCaCertificate | ConfigError::Unavailable
        ));
    }

    #[test]
    fn clients_calls_and_their_futures_cross_threads() {
        fn shared<T: Clone + Send + Sync + 'static>() {}
        fn sent<T: Send + 'static>(_: T) {}
        shared::<CanaveralClient>();
        shared::<Error>();
        let origin = ApiOrigin::new("http://127.0.0.1:1".parse().unwrap()).unwrap();
        let client =
            CanaveralClient::new(ClientOptions::new(origin, Credentials::anonymous())).unwrap();
        sent(client.get_me().send());
        sent(client.get_me().into_future());
        sent(client.watch_resources(crate::WatchScope::Installation, None));
    }
}
