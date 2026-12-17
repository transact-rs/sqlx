#![allow(dead_code)]

use crate::error::Error;
use crate::net::socket::WithSocket;
use crate::net::Socket;
use cfg_if::cfg_if;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

#[cfg(feature = "_tls-rustls")]
mod tls_rustls;

#[cfg(feature = "_tls-native-tls")]
mod tls_native_tls;

#[cfg(feature = "_tls-rustls")]
pub use tls_rustls::RustlsConnector;

mod util;

pub const DANGER_CUSTOM_RUSTLS_CONFIG: &str = "danger-custom-rustls-config";

/// X.509 Certificate input, either a file path or a PEM encoded inline certificate(s).
#[derive(Clone, Debug)]
pub enum CertificateInput {
    /// PEM encoded certificate(s)
    Inline(Vec<u8>),
    /// Path to a file containing PEM encoded certificate(s)
    File(PathBuf),
}

impl From<String> for CertificateInput {
    fn from(value: String) -> Self {
        // Leading and trailing whitespace/newlines
        let trimmed = value.trim();

        // Heuristic for PEM encoded inputs:
        // https://tools.ietf.org/html/rfc7468
        if trimmed.starts_with("-----BEGIN") && trimmed.ends_with("-----") {
            CertificateInput::Inline(value.as_bytes().to_vec())
        } else {
            CertificateInput::File(PathBuf::from(value))
        }
    }
}

impl CertificateInput {
    async fn data(&self) -> Result<Vec<u8>, std::io::Error> {
        use crate::fs;
        match self {
            CertificateInput::Inline(v) => Ok(v.clone()),
            CertificateInput::File(path) => fs::read(path).await,
        }
    }
}

impl std::fmt::Display for CertificateInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CertificateInput::Inline(v) => write!(f, "{}", String::from_utf8_lossy(v.as_slice())),
            CertificateInput::File(path) => write!(f, "file: {}", path.display()),
        }
    }
}

pub struct TlsConfig<'a> {
    pub accept_invalid_certs: bool,
    pub accept_invalid_hostnames: bool,
    pub root_cert_path: Option<&'a CertificateInput>,
    pub client_cert_path: Option<&'a CertificateInput>,
    pub client_key_path: Option<&'a CertificateInput>,

    pub include_builtin_roots: Option<bool>,

    #[cfg(feature = "_tls-rustls")]
    pub rustls_crypto_provider: Option<&'a Arc<rustls::crypto::CryptoProvider>>,
}

impl TlsConfig<'_> {
    /// Return `include_builtin_roots` if that is explicitly set.
    ///
    /// Otherwise, return `false` if `root_cert_path` is set, or `true` if not.
    ///
    /// Allows the default to work as expected re. private CA pinning
    /// while allowing explicit overrides.
    fn should_include_roots(&self) -> bool {
        self.include_builtin_roots
            .unwrap_or(self.root_cert_path.is_none())
    }

    fn error_if_roots_required(&self) -> Result<(), Error> {
        let builtin_roots_available = cfg!(any(
            feature = "_tls-rustls-native-roots",
            feature = "_tls-rustls-webpki-roots",
            feature = "_tls-native-tls"
        ));

        let builtin_roots_allowed = self.include_builtin_roots != Some(false);

        if !self.accept_invalid_certs
            && self.root_cert_path.is_none()
            && !(builtin_roots_available || builtin_roots_allowed)
        {
            let tail = if !builtin_roots_allowed {
                "explicitly disabled (`ssl_include_builtin_roots(false)`); \
                 please check connection options"
            } else {
                "not available (no TLS roots feature enabled); please check connection options \
                 or enable a feature with TLS roots (`tls-native-tls`, `tls-rustls-native-roots`, \
                 `tls-rustls-webpki-roots`)"
            };

            return Err(Error::tls(format!(
                "configuration requires certificate verification, but no explicit root certificate \
                 was specified and built-in roots are {tail}",
            )));
        }

        Ok(())
    }
}

#[derive(Debug, Clone)]
pub enum TlsConnector {
    #[cfg(feature = "_tls-native-tls")]
    NativeTls(tls_native_tls::NativeTlsConnector),
    #[cfg(feature = "_tls-rustls")]
    Rustls(RustlsConnector),

    #[cfg(not(any(feature = "_tls-native-tls", feature = "_tls-rustls")))]
    Noop,
}

#[cfg(feature = "_tls-rustls")]
impl From<RustlsConnector> for TlsConnector {
    fn from(value: RustlsConnector) -> Self {
        Self::Rustls(value)
    }
}

#[derive(Debug, Default, Clone)]
pub struct WithCachedTlsConnector<Opts> {
    options: Opts,
    connector: Arc<OnceLock<TlsConnector>>,
}

impl<Opts> WithCachedTlsConnector<Opts> {
    pub fn new(options: Opts) -> Self {
        Self {
            options,
            connector: Arc::new(OnceLock::new()),
        }
    }

    pub fn options(&self) -> &Opts {
        &self.options
    }

    /// Invalidate the cached connector and mutate the options.
    pub fn options_mut(&mut self) -> &mut Opts {
        self.connector = Arc::new(OnceLock::new());
        &mut self.options
    }

    pub fn get_connector(&self) -> Option<&TlsConnector> {
        self.connector.get()
    }

    pub fn get_connector_or_init(&self, init: impl FnOnce() -> TlsConnector) -> &TlsConnector {
        self.connector.get_or_init(init)
    }

    pub async fn get_connector_or_try_init(
        &self,
        init: impl AsyncFnOnce(&Opts) -> Result<TlsConnector, Error>,
    ) -> Result<&TlsConnector, Error> {
        if let Some(connector) = self.connector.get() {
            return Ok(connector);
        }

        let connector = init(&self.options).await?;

        Ok(self.connector.get_or_init(|| connector))
    }

    pub fn set_connector(&mut self, connector: TlsConnector) {
        *Arc::make_mut(&mut self.connector) = connector.into();
    }
}

pub async fn connector(config: TlsConfig<'_>) -> crate::Result<TlsConnector> {
    cfg_if! {
        if #[cfg(feature = "_tls-native-tls")] {
            Ok(TlsConnector::NativeTls(
                tls_native_tls::connector(config).await?,
            ))
        } else if #[cfg(feature = "_tls-rustls")] {
            Ok(TlsConnector::Rustls(tls_rustls::connector(config).await?))
        } else {
            let _ = config;
            Ok(TlsConnector::Noop)
        }
    }
}

pub async fn handshake<S, Ws>(
    socket: S,
    hostname: &str,
    connector: &TlsConnector,
    with_socket: Ws,
) -> crate::Result<Ws::Output>
where
    S: Socket,
    Ws: WithSocket,
{
    // If only one backend is enabled, this `match` should be a no-op.
    match connector {
        #[cfg(feature = "_tls-native-tls")]
        TlsConnector::NativeTls(connector) => Ok(with_socket
            .with_socket(tls_native_tls::handshake(socket, hostname, connector).await?)
            .await),
        #[cfg(feature = "_tls-rustls")]
        TlsConnector::Rustls(connector) => Ok(with_socket
            .with_socket(tls_rustls::handshake(socket, hostname, connector).await?)
            .await),
        #[cfg(not(any(feature = "_tls-native-tls", feature = "_tls-rustls")))]
        TlsConnector::Noop => {
            drop((socket, hostname, with_socket));
            Err(Error::config("SQLx driver expected TLS upgrade but no TLS feature was enabled (`tls-native-tls` or `tls-rustls`)"))
        }
    }
}

pub fn available() -> bool {
    cfg!(any(feature = "_tls-native-tls", feature = "_tls-rustls"))
}

pub fn error_if_unavailable() -> crate::Result<()> {
    if !available() {
        return Err(Error::tls(
            "TLS upgrade required by connect options \
                    but SQLx was built without TLS support enabled",
        ));
    }

    Ok(())
}
