use std::{
    fmt, io,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{FutureExt as _, future::BoxFuture};
use rustls::pki_types::ServerName;
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{OnceCell, watch};
use tokio::time::Instant;
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{
        HeaderValue, StatusCode,
        header::{LOCATION, USER_AGENT},
    },
    protocol::WebSocketConfig,
};
use url::Url;

use crate::connection::Connection;
mod reconnect;
use crate::{
    ApiVersion, Call, Error, ExposeSecret as _, Result, SecretString, Session, Trust,
    secret::SecretScrubber,
};
use reconnect::{Authenticated, Connections};

/// Keep tungstenite's default inbound message limit of 64 MiB.
const WEBSOCKET_CONFIG: Option<WebSocketConfig> = None;

/// A validated browser address for a `TrueNAS` system.
///
/// Parsing accepts an `https://` or `wss://` address without credentials, path,
/// query or fragment. Plain HTTP is refused, because `TrueNAS` revokes an API key
/// that arrives over it.
///
/// # Examples
///
/// ```
/// use truenas_core::BaseUrl;
///
/// # fn main() -> truenas_core::Result<()> {
/// let address: BaseUrl = "wss://nas.example:8443".parse()?;
/// assert_eq!(address.as_str(), "https://nas.example:8443");
///
/// assert!("http://nas.example".parse::<BaseUrl>().is_err());
/// assert!("https://nas.example/ui".parse::<BaseUrl>().is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BaseUrl {
    url: Url,
    display: String,
}

fn invalid_address() -> Error {
    Error::InvalidConnection(
        "expected an https:// or wss:// address without credentials, path, query or fragment",
    )
}

impl std::str::FromStr for BaseUrl {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        let url = Url::parse(value).map_err(|_cause| invalid_address())?;
        if matches!(url.scheme(), "http" | "ws") {
            return Err(Error::InvalidConnection(
                "use https:// or wss:// because TrueNAS would revoke the API key over plain HTTP",
            ));
        }
        let (_, authority) = value.split_once("://").ok_or_else(invalid_address)?;
        if !matches!(url.scheme(), "https" | "wss")
            || !url.has_host()
            || authority
                .strip_suffix('/')
                .unwrap_or(authority)
                .contains(['/', '\\', '@', '?', '#'])
        {
            return Err(invalid_address());
        }
        let display = if url.scheme() == "wss" {
            format!("https://{authority}")
        } else {
            value.to_owned()
        };
        Ok(Self { url, display })
    }
}

impl BaseUrl {
    /// Browser address with the secure WebSocket scheme normalized to HTTPS.
    pub fn as_str(&self) -> &str {
        &self.display
    }

    /// Starts a builder using this validated address.
    pub fn builder(
        &self,
        username: impl Into<String>,
        api_key: impl Into<SecretString>,
    ) -> ClientBuilder {
        ClientBuilder::new(Ok(self.clone()), username.into(), api_key.into())
    }
}

/// Connection settings for constructing a [`Client`] via [`Client::from_config`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Config {
    /// Validated `TrueNAS` browser address (`https://` or `wss://`).
    pub base_url: BaseUrl,
    /// Login username associated with the API key.
    pub username: String,
    /// API key used for WebSocket login.
    pub api_key: SecretString,
    /// Requested API version selector.
    pub api_version: ApiVersion,
    /// Server certificate trust policy.
    pub trust: Trust,
    /// Timeout for DNS, TCP, TLS, and WebSocket upgrade.
    pub connect_timeout: Duration,
    /// Timeout for individual JSON-RPC calls.
    pub call_timeout: Duration,
}

impl Config {
    /// Default [`Self::connect_timeout`].
    pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
    /// Default [`Self::call_timeout`].
    pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(60);

    /// Creates a connection configuration with default timeouts, pinned API version,
    /// and system certificate trust.
    pub fn new(
        base_url: BaseUrl,
        username: impl Into<String>,
        api_key: impl Into<SecretString>,
    ) -> Self {
        Self {
            base_url,
            username: username.into(),
            api_key: api_key.into(),
            api_version: ApiVersion::default(),
            trust: Trust::SystemStore,
            connect_timeout: Self::DEFAULT_CONNECT_TIMEOUT,
            call_timeout: Self::DEFAULT_CALL_TIMEOUT,
        }
    }
}

/// Settings for opening and authenticating a single connection.
#[must_use]
#[non_exhaustive]
pub struct ClientBuilder {
    base_url: Result<BaseUrl>,
    username: String,
    api_key: SecretString,
    version: ApiVersion,
    trust: Trust,
    call_timeout: Duration,
    connect_timeout: Duration,
}

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("api_key", &"[REDACTED]")
            .field("version", &self.version)
            .field("trust", &self.trust)
            .field("call_timeout", &self.call_timeout)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

impl ClientBuilder {
    fn new(base_url: Result<BaseUrl>, username: String, api_key: SecretString) -> Self {
        Self {
            base_url,
            username,
            api_key,
            version: ApiVersion::default(),
            trust: Trust::SystemStore,
            call_timeout: Config::DEFAULT_CALL_TIMEOUT,
            connect_timeout: Config::DEFAULT_CONNECT_TIMEOUT,
        }
    }

    /// Selects the server certificate trust policy.
    ///
    /// Defaults to [`Trust::SystemStore`].
    pub fn trust(mut self, trust: Trust) -> Self {
        self.trust = trust;
        self
    }

    /// Selects the API version requested when connecting.
    ///
    /// Defaults to [`ApiVersion::pinned`].
    pub fn api_version(mut self, version: ApiVersion) -> Self {
        self.version = version;
        self
    }

    /// Sets the time available for DNS, TCP, TLS and the WebSocket upgrade.
    ///
    /// Defaults to 10 seconds. A diagnostic versions request after a 404 gets the same
    /// allowance separately, and the login has its own fixed allowance of 20 seconds.
    pub fn connect_timeout(mut self, duration: Duration) -> Self {
        self.connect_timeout = duration;
        self
    }

    /// Sets the time available to a call, including time spent in the local queue.
    ///
    /// Defaults to 60 seconds. A job's run time does not count, only the calls that
    /// start and look it up.
    pub fn call_timeout(mut self, duration: Duration) -> Self {
        self.call_timeout = duration;
        self
    }

    /// Opens the WebSocket and logs in using the supplied key.
    ///
    /// # Errors
    /// Returns the errors of [`connect_lazy`](Self::connect_lazy), and
    /// [`Error::InvalidConnection`] outside a Tokio runtime.
    ///
    /// Opening the connection can return:
    ///
    /// - [`Error::CannotConnect`]: DNS, TCP, TLS or the upgrade failed or timed out.
    /// - [`Error::UntrustedCertificate`]: the trust policy rejected the certificate.
    /// - [`Error::Redirected`]: the address answered with a redirect.
    /// - [`Error::ApiVersionNotServed`]: the system does not serve the API version.
    ///
    /// Logging in can return:
    ///
    /// - [`Error::LoginFailed`]: `TrueNAS` refused the key or username.
    /// - [`Error::RateLimited`]: this address used up its login budget.
    /// - [`Error::LoginTimeout`]: no answer arrived within 20 seconds.
    /// - [`Error::Connection`]: `TrueNAS` closed the connection before login. See
    ///   [`Error::is_closed_before_login`].
    ///
    /// # Cancel safety
    /// Dropping the future abandons the attempt and closes any connection it opened.
    pub async fn connect(self) -> Result<Client> {
        self.connect_lazy()?.connect_eager().await
    }

    /// Validates the settings now and defers connecting and logging in until first use.
    ///
    /// The first use must happen inside a Tokio runtime. This method does not need one.
    ///
    /// # Errors
    /// Returns [`Error::InvalidConnection`] for an invalid address, an empty username
    /// or a malformed [`Trust::CaPem`], and [`Error::MissingApiKey`] for an empty or
    /// whitespace-only key.
    ///
    /// # Examples
    ///
    /// ```
    /// use truenas_core::{Client, Error};
    ///
    /// let blank_key = Client::builder("https://nas.example", "admin", " ").connect_lazy();
    /// assert!(matches!(blank_key, Err(Error::MissingApiKey)));
    /// ```
    pub fn connect_lazy(self) -> Result<Client> {
        let call_timeout = self.call_timeout;
        let settings = self.into_settings()?;
        let transport = TlsTransport::new(&settings.trust)?;
        Ok(Client::with_transport(
            settings,
            Box::new(transport),
            call_timeout,
        ))
    }

    fn into_settings(self) -> Result<Settings> {
        let mut url = self.base_url?.url;
        let requested = self.version.as_str().to_owned();
        url.set_scheme("wss").map_err(|()| invalid_address())?;
        url.set_path(&format!("/api/{requested}"));
        if self.username.is_empty() {
            return Err(Error::InvalidConnection("username is required"));
        }
        if self.api_key.expose_secret().trim().is_empty() {
            return Err(Error::MissingApiKey);
        }
        Ok(Settings {
            url,
            requested,
            username: self.username,
            api_key: SecretScrubber::new(self.api_key),
            trust: self.trust,
            connect_timeout: self.connect_timeout,
            last_id: Arc::default(),
        })
    }

    #[cfg(test)]
    fn lazy_with_transport(self, transport: impl Transport) -> Result<Client> {
        let call_timeout = self.call_timeout;
        let settings = self.into_settings()?;
        Ok(Client::with_transport(
            settings,
            Box::new(transport),
            call_timeout,
        ))
    }
}

enum TransportStream {
    Tls(Box<TlsStream<TcpStream>>),
    #[cfg(test)]
    Memory(tokio::io::DuplexStream),
}

impl AsyncRead for TransportStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tls(stream) => std::pin::Pin::new(stream).poll_read(cx, buf),
            #[cfg(test)]
            Self::Memory(stream) => std::pin::Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TransportStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tls(stream) => std::pin::Pin::new(stream).poll_write(cx, buf),
            #[cfg(test)]
            Self::Memory(stream) => std::pin::Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tls(stream) => std::pin::Pin::new(stream).poll_flush(cx),
            #[cfg(test)]
            Self::Memory(stream) => std::pin::Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tls(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
            #[cfg(test)]
            Self::Memory(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
        }
    }
}

trait Transport: Send + Sync + 'static {
    fn dial<'a>(&'a self, settings: &'a Settings) -> BoxFuture<'a, Result<TransportStream>>;
}

struct TlsTransport {
    connector: OnceCell<TlsConnector>,
}

impl TlsTransport {
    fn new(trust: &Trust) -> Result<Self> {
        let connector = match trust {
            Trust::CaPem(_) => {
                OnceCell::from(TlsConnector::from(Arc::new(trust.clone().config()?)))
            }
            Trust::SystemStore | Trust::Fingerprint(_) => OnceCell::new(),
        };
        Ok(Self { connector })
    }
}

impl Transport for TlsTransport {
    fn dial<'a>(&'a self, settings: &'a Settings) -> BoxFuture<'a, Result<TransportStream>> {
        async move {
            dial_tls(settings, &self.connector)
                .await
                .map(|stream| TransportStream::Tls(Box::new(stream)))
        }
        .boxed()
    }
}

struct Settings {
    url: Url,
    requested: String,
    username: String,
    api_key: SecretScrubber,
    trust: Trust,
    connect_timeout: Duration,
    last_id: Arc<Mutex<u64>>,
}

struct ClientInner {
    settings: Settings,
    transport: Box<dyn Transport>,
    connections: Connections,
}

impl ClientInner {
    async fn authenticate(&self, mut closing: watch::Receiver<bool>) -> Result<Authenticated> {
        let connection = tokio::select! {
            biased;
            _ = closing.changed() => return Err(Error::ClientClosed),
            result = self.upgrade() => result?,
        };
        let params = json!([{"mechanism":"API_KEY_PLAIN", "username": self.settings.username,
            "api_key": self.settings.api_key.expose_secret(), "login_options": {"user_info": true}}]);
        let session = tokio::select! {
            biased;
            _ = closing.changed() => {
                connection.close().await;
                return Err(Error::ClientClosed);
            }
            result = connection.login(params) => result
                .map_err(|error| error.in_reply_to("auth.login_ex", &self.settings.api_key))?,
        };
        Ok(Authenticated {
            connection,
            session,
        })
    }

    async fn upgrade(&self) -> Result<Connection> {
        let url = &self.settings.url;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|_cause| Error::InvalidConnection("invalid WebSocket URL"))?;
        request.headers_mut().insert(
            USER_AGENT,
            HeaderValue::from_static(concat!("truenas-core/", env!("CARGO_PKG_VERSION"))),
        );
        let socket = tokio::time::timeout(self.settings.connect_timeout, async {
            let stream = self.transport.dial(&self.settings).await?;
            match tokio_tungstenite::client_async_with_config(request, stream, WEBSOCKET_CONFIG)
                .await
            {
                Ok((socket, _)) => Ok(Some(socket)),
                Err(tokio_tungstenite::tungstenite::Error::Http(response))
                    if response.status() == StatusCode::NOT_FOUND =>
                {
                    Ok(None)
                }
                Err(error) => Err(upgrade_error(error, &self.settings.api_key)),
            }
        })
        .await
        .map_err(|_elapsed| {
            Error::cannot_connect(io::ErrorKind::TimedOut.into(), &self.settings.api_key)
        })??;
        let Some(socket) = socket else {
            let served = self.served_versions().await?;
            return Err(Error::ApiVersionNotServed {
                requested: self.settings.requested.clone(),
                served,
            });
        };
        Ok(Connection::start(
            socket,
            self.settings.api_key.clone(),
            Arc::clone(&self.settings.last_id),
        ))
    }

    async fn served_versions(&self) -> Result<Option<Vec<String>>> {
        let probe = async {
            let Ok(stream) = self.transport.dial(&self.settings).await else {
                return Ok(None);
            };
            crate::versions::fetch(
                stream,
                self.settings.url.authority(),
                &self.settings.api_key,
            )
            .await
        };
        tokio::time::timeout(self.settings.connect_timeout, probe)
            .await
            .unwrap_or(Ok(None))
    }
}

fn upgrade_error(error: tokio_tungstenite::tungstenite::Error, api_key: &SecretScrubber) -> Error {
    if let tokio_tungstenite::tungstenite::Error::Http(response) = error {
        let status = response.status();
        if status.is_redirection() {
            return Error::Redirected {
                status: status.as_u16(),
                target: response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .map(|target| api_key.scrub_text(target)),
            };
        }
        // Keep the HTTP status without copying sensitive headers or the body.
        return Error::cannot_connect(
            io::Error::other(format!("WebSocket upgrade: HTTP {status}")),
            api_key,
        );
    }
    if let tokio_tungstenite::tungstenite::Error::Io(cause) = error {
        return Error::cannot_connect(cause, api_key);
    }
    Error::cannot_connect(io::Error::other(error.to_string()), api_key)
}

async fn dial_tls(
    settings: &Settings,
    connector: &OnceCell<TlsConnector>,
) -> Result<TlsStream<TcpStream>> {
    let url = &settings.url;
    let host = url.host().ok_or(Error::InvalidConnection("missing host"))?;
    let hostname = match host {
        url::Host::Domain(name) => name.to_owned(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => ip.to_string(),
    };
    let name = ServerName::try_from(hostname.clone())
        .map_err(|_cause| Error::InvalidConnection("invalid TLS server name"))?;
    let connector = connector
        .get_or_try_init(|| async {
            let trust = settings.trust.clone();
            let config = tokio::task::spawn_blocking(move || trust.config())
                .await
                .map_err(|e| {
                    Error::Connection("could not load trust store", io::Error::other(e).into())
                })??;
            Ok::<_, Error>(TlsConnector::from(Arc::new(config)))
        })
        .await?;
    let tcp = connect_tcp((
        hostname.as_str(),
        url.port_or_known_default().unwrap_or(443),
    ))
    .await
    .map_err(|cause| Error::cannot_connect(cause, &settings.api_key))?;
    connector
        .connect(name, tcp)
        .await
        .map_err(|err| crate::trust::handshake_error(&hostname, err, &settings.api_key))
}

async fn connect_tcp(address: impl tokio::net::ToSocketAddrs) -> io::Result<TcpStream> {
    // Tokio resolves the name and attempts the resulting addresses in order.
    let tcp = TcpStream::connect(address).await?;
    tcp.set_nodelay(true)?;
    Ok(tcp)
}

/// A cheap-to-clone handle to one authenticated `TrueNAS` WebSocket.
///
/// All clones share the connection. If it is lost, the next call reconnects and logs
/// in again. Calls, subscriptions and job follows on the lost connection fail and are
/// never resent. After a failed attempt, calls return [`Error::CannotConnect`] without
/// dialing until a delay passes. The delay starts at 1 second and doubles up to 60,
/// except after [`Error::RateLimited`], which sets its own.
/// A login refused for good, such as an expired key, fails every later call with the
/// same error.
#[derive(Clone)]
#[non_exhaustive]
pub struct Client {
    inner: Arc<ClientInner>,
    call_timeout: Duration,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("url", &self.inner.settings.url.as_str())
            .field("username", &self.inner.settings.username)
            .field("api_key", &"[REDACTED]")
            .field("trust", &self.inner.settings.trust)
            .field("connect_timeout", &self.inner.settings.connect_timeout)
            .field("call_timeout", &self.call_timeout)
            .finish()
    }
}

impl Client {
    fn with_transport(
        settings: Settings,
        transport: Box<dyn Transport>,
        call_timeout: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(ClientInner {
                settings,
                transport,
                connections: Connections::new(),
            }),
            call_timeout,
        }
    }

    pub(crate) fn api_key(&self) -> &SecretScrubber {
        &self.inner.settings.api_key
    }

    pub(crate) fn missing_name(&self, resource: crate::Resource, name: &str) -> Error {
        resource.missing(self.api_key().scrub_text(name))
    }

    /// Starts configuring a connection to the address used for the `TrueNAS` web interface.
    pub fn builder(
        base_url: impl Into<String>,
        username: impl Into<String>,
        api_key: impl Into<SecretString>,
    ) -> ClientBuilder {
        ClientBuilder::new(base_url.into().parse(), username.into(), api_key.into())
    }

    /// Starts configuring a connection from a [`Config`].
    pub fn from_config(config: &Config) -> ClientBuilder {
        config
            .base_url
            .builder(config.username.clone(), config.api_key.clone())
            .trust(config.trust.clone())
            .api_version(config.api_version.clone())
            .connect_timeout(config.connect_timeout)
            .call_timeout(config.call_timeout)
    }

    async fn connect_eager(self) -> Result<Self> {
        self.inner
            .connections
            .connect_eager(|closing| self.inner.authenticate(closing))
            .await?;
        Ok(self)
    }

    async fn acquire(&self, deadline: Option<Instant>) -> Result<Arc<Authenticated>> {
        self.inner
            .connections
            .acquire(deadline, |closing| {
                let inner = Arc::clone(&self.inner);
                async move { inner.authenticate(closing).await }
            })
            .await
    }

    /// Reads the served API versions, oldest first.
    ///
    /// Sends a separate unauthenticated HTTPS request using this client's TLS trust and
    /// connection timeout. Returns `None` when the list is unavailable or the client is
    /// closed.
    pub async fn served_api_versions(&self) -> Option<Vec<String>> {
        let mut closed = self.inner.connections.closed_signal();
        tokio::select! {
            biased;
            _ = closed.wait_for(|closed| *closed) => None,
            result = self.inner.served_versions() => {
                let mut versions = result.ok()??;
                versions.sort_by_cached_key(|version| crate::versions::version_parts(version));
                Some(versions)
            }
        }
    }

    /// Connects if needed and retrieves the current login snapshot.
    ///
    /// # Errors
    /// Returns [`Error::CallTimedOut`] if connecting outlasts the call timeout,
    /// [`Error::ClientClosed`] after [`close`](Self::close), or any error of
    /// [`ClientBuilder::connect`].
    pub async fn session(&self) -> Result<Session> {
        let deadline = Instant::now().checked_add(self.call_timeout);
        Ok(self.acquire(deadline).await?.session.clone())
    }

    pub(crate) async fn request(&self, method: String, params: Value) -> Result<Box<RawValue>> {
        let deadline = Instant::now().checked_add(self.call_timeout);
        let active = self.acquire(deadline).await?;
        active.connection.request(method, params, deadline).await
    }

    /// Subscribes to the exact event name, including `*` or source parameters.
    ///
    /// Returns once `TrueNAS` acknowledges the subscription. Query the current state
    /// after that and follow the deliveries from there.
    ///
    /// A `*` reader receives every event on this client's connection, including events
    /// received only because this client also subscribed to another name, such as a
    /// parameterised source.
    ///
    /// # Errors
    /// Returns [`Error::NotAuthorized`] when the key may not subscribe to the name. A
    /// mistyped name gives the same error, except with a full-admin key: `TrueNAS`
    /// accepts it and delivers nothing. Other failures are those of [`Call::send`].
    ///
    /// # Cancel safety
    /// Dropping the future releases the subscription.
    pub async fn subscribe(&self, name: impl Into<String>) -> Result<crate::Subscription> {
        let deadline = Instant::now().checked_add(self.call_timeout);
        let active = self.acquire(deadline).await?;
        active.connection.subscribe(name.into(), deadline).await
    }

    /// Builds a raw call to any method.
    ///
    /// Pass a positional array or tuple, or `()` for no arguments. In a tuple, a
    /// trailing `None` is left out and any other `None` is sent as null. Arguments
    /// that do not serialize to an array make the call return [`Error::InvalidParams`]
    /// when it is previewed or sent.
    ///
    /// # Examples
    ///
    /// ```
    /// use serde_json::json;
    /// use truenas_core::Client;
    ///
    /// # fn main() -> truenas_core::Result<()> {
    /// let client = Client::builder("https://nas.example", "admin", "1-key").connect_lazy()?;
    ///
    /// assert_eq!(client.call("system.version", ()).params()?, &json!([]));
    ///
    /// let omitted = client.call("pool.query", (json!([]), None::<bool>));
    /// assert_eq!(omitted.params()?, &json!([[]]));
    ///
    /// let explicit = client.call("example.method", (None::<bool>, 1));
    /// assert_eq!(explicit.params()?, &json!([null, 1]));
    ///
    /// assert!(client.call("core.ping", json!({})).params().is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub fn call(&self, method: impl Into<String>, params: impl Serialize) -> Call<Value> {
        Call::new(self.clone(), method.into(), params)
    }

    /// Builds a raw call to a method that runs as a job.
    ///
    /// Arguments follow the same rules as [`call`](Self::call).
    pub fn job(&self, method: impl Into<String>, params: impl Serialize) -> crate::JobCall<Value> {
        crate::JobCall(self.call(method, params))
    }

    pub(crate) async fn track_job(
        &self,
        request: crate::connection::JobRequest,
        params: Value,
        translate: Option<crate::call::ErrorTranslator>,
    ) -> Result<(crate::jobs::Tracking, crate::connection::JobInterest)> {
        let deadline = Instant::now().checked_add(self.call_timeout);
        let active = self.acquire(deadline).await?;
        active
            .connection
            .track_job(request, params, translate, deadline)
            .await
    }

    /// Returns a handle to the same connection with a separate timeout for its calls.
    ///
    /// The allowance includes time spent waiting for a slot on the connection.
    #[must_use]
    pub fn with_call_timeout(&self, duration: Duration) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            call_timeout: duration,
        }
    }

    /// Closes the shared connection for all handles and waits for its shutdown.
    ///
    /// Calls and job starts already sent return [`Error::CallInterrupted`] and may still
    /// take effect on `TrueNAS`. Everything else still pending, and later calls on any
    /// handle, return [`Error::ClientClosed`]. Jobs already started keep running. A peer
    /// that does not answer the close frame is given up on after 2 seconds.
    ///
    /// # Cancel safety
    /// The client is closed as soon as the future is first polled. Dropping it after
    /// that only stops the wait.
    pub async fn close(&self) {
        self.inner.connections.close().await;
    }
}

#[cfg(test)]
mod tests;
