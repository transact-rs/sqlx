use sqlx_core::net::tls::WithCachedTlsConnector;
use sqlx_core::net::UrlHost;
pub use ssl_mode::PgSslMode;
use std::borrow::Cow;
use std::env::var;
use std::ffi::OsStr;
use std::fmt::{self, Display, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use crate::{connection::LogSettings, net::tls::CertificateInput};

#[cfg(feature = "_tls-rustls")]
use std::sync::Arc;

mod connect;
mod parse;
mod pgpass;
mod ssl_mode;

#[doc = include_str!("doc.md")]
#[derive(Debug, Clone)]
pub struct PgConnectOptions {
    pub(crate) host: UrlHost,
    pub(crate) port: u16,
    pub(crate) hostaddr: Option<IpAddr>,
    pub(crate) socket: Option<PathBuf>,
    pub(crate) username: String,
    pub(crate) password: Option<String>,
    pub(crate) passfile_paths: Vec<PathBuf>,
    pub(crate) database: Option<String>,
    pub(crate) ssl: WithCachedTlsConnector<SslOptions>,
    pub(crate) statement_cache_capacity: usize,
    pub(crate) application_name: Option<String>,
    pub(crate) log_settings: LogSettings,
    pub(crate) extra_float_digits: Option<Cow<'static, str>>,
    pub(crate) options: Option<String>,
}

impl Default for PgConnectOptions {
    fn default() -> Self {
        Self::new_without_pgpass().apply_pgpass()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SslOptions {
    pub(crate) ssl_mode: PgSslMode,
    pub(crate) ssl_root_cert: Option<CertificateInput>,
    pub(crate) ssl_client_cert: Option<CertificateInput>,
    pub(crate) ssl_client_key: Option<CertificateInput>,

    pub(crate) include_builtin_roots: Option<bool>,
    pub(crate) danger_custom_rustls_config: bool,

    #[cfg(feature = "_tls-rustls")]
    pub(crate) rustls_crypto_provider: Option<Arc<rustls::crypto::CryptoProvider>>,

    #[cfg(feature = "_tls-rustls")]
    pub(crate) rustls_config: Option<Arc<rustls::ClientConfig>>,
}

impl PgConnectOptions {
    /// Create a default set of connection options populated from the current environment.
    ///
    /// This behaves as if parsed from the connection string `postgres://`
    ///
    /// See the type-level documentation for details.
    pub fn new() -> Self {
        Self::new_without_pgpass().apply_pgpass()
    }

    /// Create a default set of connection options _without_ reading from `passfile`.
    ///
    /// Equivalent to [`PgConnectOptions::new()`] but `passfile` is ignored.
    ///
    /// See the type-level documentation for details.
    pub fn new_without_pgpass() -> Self {
        let port = var("PGPORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5432);

        let host = var("PGHOST").ok().unwrap_or_else(|| default_host(port));

        let username = if let Ok(username) = var("PGUSER") {
            username
        } else if let Ok(username) = whoami::username() {
            username
        } else {
            // keep the same fallback as previous version
            "unknown".to_string()
        };

        let database = var("PGDATABASE").ok();

        PgConnectOptions {
            port,
            host: host.into(),
            hostaddr: var("PGHOSTADDR")
                .ok()
                .and_then(|hostaddr| hostaddr.parse().ok()),
            socket: None,
            username,
            password: var("PGPASSWORD").ok(),
            passfile_paths: vec![],
            database,
            ssl: WithCachedTlsConnector::new(SslOptions {
                ssl_mode: var("PGSSLMODE")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_default(),
                ssl_root_cert: var("PGSSLROOTCERT").ok().map(CertificateInput::from),
                ssl_client_cert: var("PGSSLCERT").ok().map(CertificateInput::from),
                // As of writing, the implementation of `From<String>` only looks for
                // `-----BEGIN CERTIFICATE-----` and so will not attempt to parse
                // a PEM-encoded private key.
                ssl_client_key: var("PGSSLKEY").ok().map(CertificateInput::from),
                include_builtin_roots: None,
                danger_custom_rustls_config: false,
                #[cfg(feature = "_tls-rustls")]
                rustls_crypto_provider: None,
                #[cfg(feature = "_tls-rustls")]
                rustls_config: None,
            }),
            statement_cache_capacity: 100,
            application_name: var("PGAPPNAME").ok(),
            extra_float_digits: Some("2".into()),
            log_settings: Default::default(),
            options: var("PGOPTIONS").ok(),
        }
    }

    pub(crate) fn apply_pgpass(mut self) -> Self {
        if self.password.is_none() {
            self.password = pgpass::load_password(
                self.host.original(),
                self.port,
                &self.username,
                self.database.as_deref(),
                &self.passfile_paths,
            );
        }

        self
    }

    /// Sets the name of the host to connect to.
    ///
    /// If a host name begins with a slash, it specifies
    /// Unix-domain communication rather than TCP/IP communication; the value is the name of
    /// the directory in which the socket file is stored.
    ///
    /// The default behavior when host is not specified, or is empty,
    /// is to connect to a Unix-domain socket
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .host("localhost");
    /// ```
    pub fn host(mut self, host: &str) -> Self {
        self.host.set(host);
        self
    }

    /// Sets the port to connect to at the server host.
    ///
    /// The default port for PostgreSQL is `5432`.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .port(5432);
    /// ```
    pub fn port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Override hostname resolution with a preset IP address.
    ///
    /// [`Self::host()`] is still used for TLS server name identification (SNI) if
    /// [`Self::ssl_mode()`] is [`PgSslMode::VerifyFull`].
    ///
    /// This avoids DNS lookup overhead if the server IP is already known,
    /// allows connecting to a host through a proxy,
    /// or allows using SNI when connecting to a host that is not listed in DNS.
    ///
    /// Defaults to `None`.
    ///
    /// Has no effect if [`Self::socket()`] is set.
    pub fn hostaddr(mut self, hostaddr: impl Into<IpAddr>) -> Self {
        self.hostaddr = Some(hostaddr.into());
        self
    }

    /// Sets a custom path to a directory containing a unix domain socket,
    /// switching the connection method from TCP to the corresponding socket.
    ///
    /// By default set to `None`.
    pub fn socket(mut self, path: impl AsRef<Path>) -> Self {
        self.socket = Some(path.as_ref().to_path_buf());
        self
    }

    /// Sets the username to connect as.
    ///
    /// Defaults to be the same as the operating system name of
    /// the user running the application.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .username("postgres");
    /// ```
    pub fn username(mut self, username: &str) -> Self {
        username.clone_into(&mut self.username);
        self
    }

    /// Sets the password to use if the server demands password authentication.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .username("root")
    ///     .password("safe-and-secure");
    /// ```
    pub fn password(mut self, password: &str) -> Self {
        self.password = Some(password.to_owned());
        self
    }

    /// Sets the paths to try when looking for the pgpass file.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .passfile_paths(&["/non/default/pgpass"]);
    /// ```
    pub fn passfile_paths<P>(mut self, paths: impl IntoIterator<Item = P>) -> Self
    where
        P: Into<PathBuf> + AsRef<OsStr>,
    {
        self.passfile_paths = paths.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the database name. Defaults to be the same as the user name.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .database("postgres");
    /// ```
    pub fn database(mut self, database: &str) -> Self {
        self.database = Some(database.to_owned());
        self
    }

    /// Sets whether or with what priority a secure SSL TCP/IP connection will be negotiated
    /// with the server.
    ///
    /// By default, the SSL mode is [`Prefer`](PgSslMode::Prefer), and the client will
    /// first attempt an SSL connection but fallback to a non-SSL connection on failure.
    ///
    /// Ignored for Unix domain socket communication.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::{PgSslMode, PgConnectOptions};
    /// let options = PgConnectOptions::new()
    ///     .ssl_mode(PgSslMode::Require);
    /// ```
    pub fn ssl_mode(mut self, mode: PgSslMode) -> Self {
        self.ssl.options_mut().ssl_mode = mode;
        self
    }

    /// Sets the name of a file containing SSL certificate authority (CA) certificate(s).
    /// If the file exists, the server's certificate will be verified to be signed by
    /// one of these authorities.
    ///
    /// Ignored if a custom [`rustls::ClientConfig`] is set.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::{PgSslMode, PgConnectOptions};
    /// let options = PgConnectOptions::new()
    ///     // Providing a CA certificate with less than VerifyCa is pointless
    ///     .ssl_mode(PgSslMode::VerifyCa)
    ///     .ssl_root_cert("./ca-certificate.crt");
    /// ```
    pub fn ssl_root_cert(mut self, cert: impl AsRef<Path>) -> Self {
        self.ssl.options_mut().ssl_root_cert =
            Some(CertificateInput::File(cert.as_ref().to_path_buf()));
        self
    }

    /// Sets the name of a file containing SSL client certificate.
    ///
    /// Ignored if a custom [`rustls::ClientConfig`] is set.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::{PgSslMode, PgConnectOptions};
    /// let options = PgConnectOptions::new()
    ///     // Providing a CA certificate with less than VerifyCa is pointless
    ///     .ssl_mode(PgSslMode::VerifyCa)
    ///     .ssl_client_cert("./client.crt");
    /// ```
    pub fn ssl_client_cert(mut self, cert: impl AsRef<Path>) -> Self {
        self.ssl.options_mut().ssl_client_cert =
            Some(CertificateInput::File(cert.as_ref().to_path_buf()));
        self
    }

    /// Sets the SSL client certificate as a PEM-encoded byte slice.
    ///
    /// This should be an ASCII-encoded blob that starts with `-----BEGIN CERTIFICATE-----`.
    ///
    /// Ignored if a custom [`rustls::ClientConfig`] is set.
    ///
    /// # Example
    /// Note: embedding SSL certificates and keys in the binary is not advised.
    /// This is for illustration purposes only.
    ///
    /// ```rust
    /// # use sqlx_postgres::{PgSslMode, PgConnectOptions};
    ///
    /// const CERT: &[u8] = b"\
    /// -----BEGIN CERTIFICATE-----
    /// <Certificate data here.>
    /// -----END CERTIFICATE-----";
    ///
    /// let options = PgConnectOptions::new()
    ///     // Providing a CA certificate with less than VerifyCa is pointless
    ///     .ssl_mode(PgSslMode::VerifyCa)
    ///     .ssl_client_cert_from_pem(CERT);
    /// ```
    pub fn ssl_client_cert_from_pem(mut self, cert: impl AsRef<[u8]>) -> Self {
        self.ssl.options_mut().ssl_client_cert =
            Some(CertificateInput::Inline(cert.as_ref().to_vec()));
        self
    }

    /// Sets the name of a file containing SSL client key.
    ///
    /// Ignored if a custom [`rustls::ClientConfig`] is set.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::{PgSslMode, PgConnectOptions};
    /// let options = PgConnectOptions::new()
    ///     // Providing a CA certificate with less than VerifyCa is pointless
    ///     .ssl_mode(PgSslMode::VerifyCa)
    ///     .ssl_client_key("./client.key");
    /// ```
    pub fn ssl_client_key(mut self, key: impl AsRef<Path>) -> Self {
        self.ssl.options_mut().ssl_client_key =
            Some(CertificateInput::File(key.as_ref().to_path_buf()));
        self
    }

    /// Sets the SSL client key as a PEM-encoded byte slice.
    ///
    /// This should be an ASCII-encoded blob that starts with `-----BEGIN PRIVATE KEY-----`.
    ///
    /// Ignored if a custom [`rustls::ClientConfig`] is set.
    ///
    /// # Example
    /// Note: embedding SSL certificates and keys in the binary is not advised.
    /// This is for illustration purposes only.
    ///
    /// ```rust
    /// # use sqlx_postgres::{PgSslMode, PgConnectOptions};
    ///
    /// const KEY: &[u8] = b"\
    /// -----BEGIN PRIVATE KEY-----
    /// <Private key data here.>
    /// -----END PRIVATE KEY-----";
    ///
    /// let options = PgConnectOptions::new()
    ///     // Providing a CA certificate with less than VerifyCa is pointless
    ///     .ssl_mode(PgSslMode::VerifyCa)
    ///     .ssl_client_key_from_pem(KEY);
    /// ```
    pub fn ssl_client_key_from_pem(mut self, key: impl AsRef<[u8]>) -> Self {
        self.ssl.options_mut().ssl_client_key =
            Some(CertificateInput::Inline(key.as_ref().to_vec()));
        self
    }

    /// Sets PEM encoded trusted SSL Certificate Authorities (CA).
    ///
    /// Ignored if a custom [`rustls::ClientConfig`] is set.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::{PgSslMode, PgConnectOptions};
    /// let options = PgConnectOptions::new()
    ///     // Providing a CA certificate with less than VerifyCa is pointless
    ///     .ssl_mode(PgSslMode::VerifyCa)
    ///     .ssl_root_cert_from_pem(vec![]);
    /// ```
    pub fn ssl_root_cert_from_pem(mut self, pem_certificate: Vec<u8>) -> Self {
        self.ssl.options_mut().ssl_root_cert = Some(CertificateInput::Inline(pem_certificate));
        self
    }

    /// Control the use of built-in TLS roots (a.k.a. CA certificates or trust anchors).
    ///
    /// # Sources
    /// If using the `tls-native-tls` feature, the native implementation
    /// (e.g. OpenSSL, SChannel, Security Framework) searches the system CA certificates store
    /// during certificate verification. The default location depends on the operating system.
    ///
    /// This may include checking system Certificate Revocation Lists (CRLs), if applicable.
    /// CRLs are generally not included in Linux distributions due to a lack of a standard.
    ///
    /// If `tls-rustls-native-roots` is enabled, system CA certificates are loaded
    /// using [`rustls-native-certs`](https://docs.rs/rustls-native-certs/latest/rustls_native_certs/).
    ///
    /// Note that CRLs, if present, are not loaded or checked when using `rustls-native-certs`.
    ///
    /// If `tls-rustls-webpki-roots` is enabled, [`webpki_roots::TLS_SERVER_ROOTS`](https://docs.rs/webpki-roots/latest/webpki_roots/constant.TLS_SERVER_ROOTS.html)
    /// is used as the built-in trust store. `webpki-roots` does not include a CRL.
    ///
    /// If neither feature is enabled, no built-in roots are available and the trust store defaults
    /// to empty. If the trust store is empty, [`ssl_root_cert`] must be explicitly set or
    /// all connection attempts to fail if using [`PgSslMode::VerifyCa`] or
    /// [`PgSslMode::VerifyFull`], as the server certificate cannot be verified.
    ///
    /// # Behavior
    /// Note that this setter does nothing if [`rustls_config`][Self::rustls_config] is set,
    /// as TLS certificate verification is entirely governed by your custom `rustls::ClientConfig`.
    ///
    /// ## If Set Explicitly to `true`
    /// Built-in roots, if available, are always included during connection.
    ///
    /// ## If Set Explicitly to `false`
    /// Built-in roots are never used during connection, whether available or not.
    ///
    /// Note that setting this to `false` without setting [`ssl_root_cert`] will cause
    /// all connection attempts to fail if using [`PgSslMode::VerifyCa`] or
    /// [`PgSslMode::VerifyFull`], as the server certificate cannot be verified
    /// without a trust anchor.
    ///
    /// ## Default
    /// If [`ssl_root_cert`] is set and this option is not explicitly set to `true`, then built-in roots
    /// are **not** used. This allows for pinning a private Certificate Authority
    /// and matches the behavior of `libpq`.
    ///
    /// If `ssl_ca` is **not** set, the built-in roots are included by default unless this option
    /// is explicitly set to `false`. This also matches the behavior of `libpq`.
    ///
    /// [`ssl_root_cert`]: Self::ssl_root_cert
    pub fn ssl_include_builtin_roots(mut self, flag: bool) -> Self {
        self.ssl.options_mut().include_builtin_roots = Some(flag);
        self
    }

    /// Set a custom [`CryptoProvider`][rustls::crypto::CryptoProvider] for RusTLS.
    ///
    /// Must be set if a default crypto provider feature is not enabled (`tls-rustls-aws-lc-rs` or
    /// `tls-rustls-ring`). Overrides the default crypto provider features if they are enabled.
    ///
    /// This is a no-op if the `tls-native-tls` feature is also enabled,
    /// or an explicit `rustls::ClientConfig` is set (with [`Self::rustls_config()`].
    ///
    /// # Example: `rustls-graviola`
    /// [`rustls-graviola`] is a pure Rust cryptography provider being developed by some of RusTLS's
    /// core maintainers. It is difficult to recommend as the default choice yet (see [issue #4213]),
    /// but it can be used today with this API:
    ///
    /// ```
    /// use sqlx::postgres::PgConnectOptions;
    ///
    /// let opts = PgConnectOptions::new()
    ///     .rustls_crypto_provider(rustls_graviola::default_provider());
    /// ```
    ///
    /// [`rustls-graviola`]: https://docs.rs/rustls-graviola
    /// [issue #4213]: https://github.com/transact-rs/sqlx/issues/4213
    ///
    /// # Note: Global Crypto Provider is Ignored
    /// The global `CryptoProvider` (as determined by [`CryptoProvider::get_default()`]) is
    /// deliberately ignored by SQLx. This is because, in the coming RusTLS 0.24 release,
    /// [this API has been deleted from RusTLS](https://docs.rs/rustls/0.24.0-dev.3/rustls/index.html#cryptography-providers),
    /// so it makes little sense to write code that depends on it at this point.
    ///
    /// If you want to use the global `CryptoProvider`, you can set it yourself:
    /// ```rust,no_run
    /// use sqlx::postgres::PgConnectOptions;
    ///
    /// let opts = PgConnectOptions::new()
    ///     .rustls_crypto_provider(
    ///         rustls::crypto::CryptoProvider::get_default()
    ///             .expect("a RusTLS CryptoProvider must be set")
    ///             .clone()
    ///     );
    /// ```
    ///
    /// [`CryptoProvider::get_default()`]: rustls::crypto::CryptoProvider::get_default
    #[cfg(feature = "_tls-rustls")]
    pub fn rustls_crypto_provider(
        mut self,
        provider: impl Into<Arc<rustls::crypto::CryptoProvider>>,
    ) -> Self {
        self.ssl.options_mut().rustls_crypto_provider = Some(provider.into());
        self
    }

    /// Set a custom [`ClientConfig`][rustls::ClientConfig] for RusTLS.
    ///
    /// This may be used to override nearly all of SQLx's TLS behavior, including
    /// client and server certificate verification, and `CryptoProvider` configuration.
    ///
    /// This takes precedent **even if the `tls-native-tls` feature is enabled**.
    /// This can be used to override the default behavior if a transitive dependency
    /// unconditionally enables this feature.
    ///
    /// # Interaction with SSL Options
    ///
    /// ## [`ssl_mode`][Self::ssl_mode]
    ///
    /// * [`PgSslMode::Disable`], [`Allow`][PgSslMode::Allow], [`Prefer`][PgSslMode::Prefer],
    ///   and [`Require`] function as documented.
    ///
    /// * [`PgSslMode::VerifyCa`] and [`VerifyFull`] function the same as [`Require`].
    ///
    /// [`Require`]: PgSslMode::Require
    /// [`VerifyFull`]: PgSslMode::VerifyFull
    ///
    /// ## All Other Options
    ///
    /// All other SSL options are no-ops when a custom `ClientConfig` is set.
    /// All behavior must be configured or implemented through the `ClientConfig` itself.
    ///
    /// For client authentication (mTLS), use one of `ConfigBuilder::with_client_auth_cert()`,
    /// `ConfigBuilder::with_client_cert_resolver()` or `ConfigBuilder::with_no_client_auth()`.
    ///
    /// Server certificate verification and Server Name Identification (SNI) must be handled
    /// (or bypassed) by the [`ServerCertVerifier`] set when building the `ClientConfig`.
    /// Default implementations are offered by `ConfigBuilder::with_root_certificates()`
    /// and `ConfigBuilder::with_webpki_verifier()`.
    ///
    /// See [`rustls::ConfigBuilder`] for details and links.
    ///
    /// See also [`rustls-platform-verifier`] for the way to handle system TLS roots
    /// as recommended by the RusTLS maintainers.
    ///
    /// # Note: Session Resumption and Proxies
    ///
    /// [`rustls::ClientConfig::resumption`] defaults to allowing TLS 1.2 Session Tickets to be
    /// shared across connections. This may cause connection issues with naive proxies,
    /// as a session ticket for one node may not be valid for another.
    ///
    /// For this reason, SQLx defaults to _disabling_ session resumption when it creates its own
    /// `ClientConfig`.
    ///
    /// Before passing a custom config, consider your production infrastructure
    /// and whether it makes sense to leave resumption enabled.
    ///
    /// Disabling resumption must be done explicitly _after_ building the `ClientConfig`:
    ///
    /// ```ignore
    /// client_config.resumption = rustls::client::Resumption::disabled();
    /// ```
    ///
    /// [`ServerCertVerifier`]: rustls::client::danger::ServerCertVerifier
    /// [`rustls::ConfigBuilder`]: rustls::ConfigBuilder#clientconfig-certificate-configuration
    /// [`rustls-platform-verifier`]: https://docs.rs/rustls-platform-verifier/latest/rustls_platform_verifier/
    #[cfg(feature = "_tls-rustls")]
    pub fn rustls_config(mut self, config: impl Into<Arc<rustls::ClientConfig>>) -> Self {
        self.ssl.options_mut().danger_custom_rustls_config = true;

        // Considered setting the connector directly,
        // but any SSL setters after this would immediately override it.
        self.ssl.options_mut().rustls_config = Some(config.into());

        self
    }

    /// Sets the capacity of the connection's statement cache in a number of stored
    /// distinct statements. Caching is handled using LRU, meaning when the
    /// amount of queries hits the defined limit, the oldest statement will get
    /// dropped.
    ///
    /// The default cache capacity is 100 statements.
    pub fn statement_cache_capacity(mut self, capacity: usize) -> Self {
        self.statement_cache_capacity = capacity;
        self
    }

    /// Sets the application name. Defaults to None
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .application_name("my-app");
    /// ```
    pub fn application_name(mut self, application_name: &str) -> Self {
        self.application_name = Some(application_name.to_owned());
        self
    }

    /// Sets or removes the `extra_float_digits` connection option.
    ///
    /// This changes the default precision of floating-point values returned in text mode (when
    /// not using prepared statements such as calling methods of [`Executor`] directly).
    ///
    /// Historically, Postgres would by default round floating-point values to 6 and 15 digits
    /// for `float4`/`REAL` (`f32`) and `float8`/`DOUBLE` (`f64`), respectively, which would mean
    /// that the returned value may not be exactly the same as its representation in Postgres.
    ///
    /// The nominal range for this value is `-15` to `3`, where negative values for this option
    /// cause floating-points to be rounded to that many fewer digits than normal (`-1` causes
    /// `float4` to be rounded to 5 digits instead of six, or 14 instead of 15 for `float8`),
    /// positive values cause Postgres to emit that many extra digits of precision over default
    /// (or simply use maximum precision in Postgres 12 and later),
    /// and 0 means keep the default behavior (or the "old" behavior described above
    /// as of Postgres 12).
    ///
    /// SQLx sets this value to 3 by default, which tells Postgres to return floating-point values
    /// at their maximum precision in the hope that the parsed value will be identical to its
    /// counterpart in Postgres. This is also the default in Postgres 12 and later anyway.
    ///
    /// However, older versions of Postgres and alternative implementations that talk the Postgres
    /// protocol may not support this option, or the full range of values.
    ///
    /// If you get an error like "unknown option `extra_float_digits`" when connecting, try
    /// setting this to `None` or consult the manual of your database for the allowed range
    /// of values.
    ///
    /// For more information, see:
    /// * [Postgres manual, 20.11.2: Client Connection Defaults; Locale and Formatting][20.11.2]
    /// * [Postgres manual, 8.1.3: Numeric Types; Floating-point Types][8.1.3]
    ///
    /// [`Executor`]: crate::executor::Executor
    /// [20.11.2]: https://www.postgresql.org/docs/current/runtime-config-client.html#RUNTIME-CONFIG-CLIENT-FORMAT
    /// [8.1.3]: https://www.postgresql.org/docs/current/datatype-numeric.html#DATATYPE-FLOAT
    ///
    /// ### Examples
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    ///
    /// let mut options = PgConnectOptions::new()
    ///     // for Redshift and Postgres 10
    ///     .extra_float_digits(2);
    ///
    /// let mut options = PgConnectOptions::new()
    ///     // don't send the option at all (Postgres 9 and older)
    ///     .extra_float_digits(None);
    /// ```
    pub fn extra_float_digits(mut self, extra_float_digits: impl Into<Option<i8>>) -> Self {
        self.extra_float_digits = extra_float_digits.into().map(|it| it.to_string().into());
        self
    }

    /// Set additional startup options for the connection as a list of key-value pairs.
    ///
    /// Escapes the options’ backslash and space characters as per
    /// https://www.postgresql.org/docs/current/libpq-connect.html#LIBPQ-CONNECT-OPTIONS
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .options([("geqo", "off"), ("statement_timeout", "5min")]);
    /// ```
    pub fn options<K, V, I>(mut self, options: I) -> Self
    where
        K: Display,
        V: Display,
        I: IntoIterator<Item = (K, V)>,
    {
        // Do this in here so `options_str` is only set if we have an option to insert
        let options_str = self.options.get_or_insert_with(String::new);
        for (k, v) in options {
            if !options_str.is_empty() {
                options_str.push(' ');
            }

            options_str.push_str("-c ");
            write!(PgOptionsWriteEscaped(options_str), "{k}={v}").ok();
        }
        self
    }

    /// We try using a socket if hostname starts with `/` or if socket parameter
    /// is specified.
    pub(crate) fn make_socket_path(&self) -> Option<String> {
        match self.socket {
            Some(ref socket) => {
                let full_path = format!("{}/.s.PGSQL.{}", socket.display(), self.port);
                Some(full_path)
            }
            None if self.host.original().starts_with('/') => {
                let full_path = format!("{}/.s.PGSQL.{}", self.host.original(), self.port);
                Some(full_path)
            }
            _ => None,
        }
    }
}

impl PgConnectOptions {
    /// Get the current host.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .host("127.0.0.1");
    /// assert_eq!(options.get_host(), "127.0.0.1");
    /// ```
    pub fn get_host(&self) -> &str {
        self.host.original()
    }

    /// Get the server's port.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .port(6543);
    /// assert_eq!(options.get_port(), 6543);
    /// ```
    pub fn get_port(&self) -> u16 {
        self.port
    }

    /// Get the socket path.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .socket("/tmp");
    /// assert!(options.get_socket().is_some());
    /// ```
    pub fn get_socket(&self) -> Option<&PathBuf> {
        self.socket.as_ref()
    }

    /// Get the server's port.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .username("foo");
    /// assert_eq!(options.get_username(), "foo");
    /// ```
    pub fn get_username(&self) -> &str {
        &self.username
    }

    /// Get the current database name.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .database("postgres");
    /// assert!(options.get_database().is_some());
    /// ```
    pub fn get_database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    /// Get the SSL mode.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::{PgConnectOptions, PgSslMode};
    /// let options = PgConnectOptions::new();
    /// assert!(matches!(options.get_ssl_mode(), PgSslMode::Prefer));
    /// ```
    pub fn get_ssl_mode(&self) -> PgSslMode {
        self.ssl.options().ssl_mode
    }

    /// Get the application name.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .application_name("service");
    /// assert!(options.get_application_name().is_some());
    /// ```
    pub fn get_application_name(&self) -> Option<&str> {
        self.application_name.as_deref()
    }

    /// Get the options.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use sqlx_postgres::PgConnectOptions;
    /// let options = PgConnectOptions::new()
    ///     .options([("foo", "bar")]);
    /// assert!(options.get_options().is_some());
    /// ```
    pub fn get_options(&self) -> Option<&str> {
        self.options.as_deref()
    }
}

fn default_host(port: u16) -> String {
    // try to check for the existence of a unix socket and uses that
    let socket = format!(".s.PGSQL.{port}");
    let candidates = [
        "/var/run/postgresql", // Debian
        "/private/tmp",        // OSX (homebrew)
        "/tmp",                // Default
    ];

    for candidate in &candidates {
        if Path::new(candidate).join(&socket).exists() {
            return candidate.to_string();
        }
    }

    // fallback to localhost if no socket was found
    "localhost".to_owned()
}

/// Writer that escapes passed-in PostgreSQL options.
///
/// Escapes backslashes and spaces with an additional backslash according to
/// https://www.postgresql.org/docs/current/libpq-connect.html#LIBPQ-CONNECT-OPTIONS
#[derive(Debug)]
struct PgOptionsWriteEscaped<'a>(&'a mut String);

impl Write for PgOptionsWriteEscaped<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let mut span_start = 0;

        for (span_end, matched) in s.match_indices([' ', '\\']) {
            write!(self.0, r"{}\{matched}", &s[span_start..span_end])?;
            span_start = span_end + matched.len();
        }

        // Write the rest of the string after the last match, or all of it if no matches
        self.0.push_str(&s[span_start..]);

        Ok(())
    }

    fn write_char(&mut self, ch: char) -> fmt::Result {
        if matches!(ch, ' ' | '\\') {
            self.0.push('\\');
        }

        self.0.push(ch);

        Ok(())
    }
}

#[test]
fn test_options_formatting() {
    let options = PgConnectOptions::new().options([("geqo", "off")]);
    assert_eq!(options.options, Some("-c geqo=off".to_string()));
    let options = options.options([("search_path", "sqlx")]);
    assert_eq!(
        options.options,
        Some("-c geqo=off -c search_path=sqlx".to_string())
    );
    let options = PgConnectOptions::new().options([("geqo", "off"), ("statement_timeout", "5min")]);
    assert_eq!(
        options.options,
        Some("-c geqo=off -c statement_timeout=5min".to_string())
    );
    // https://www.postgresql.org/docs/current/libpq-connect.html#LIBPQ-CONNECT-OPTIONS
    let options =
        PgConnectOptions::new().options([("application_name", r"/back\slash/ and\ spaces")]);
    assert_eq!(
        options.options,
        Some(r"-c application_name=/back\\slash/\ and\\\ spaces".to_string())
    );
    let options = PgConnectOptions::new();
    assert_eq!(options.options, None);
}

#[test]
fn test_pg_write_escaped() {
    let mut buf = String::new();
    let mut x = PgOptionsWriteEscaped(&mut buf);
    x.write_str("x").unwrap();
    x.write_str("").unwrap();
    x.write_char('\\').unwrap();
    x.write_str("y \\").unwrap();
    x.write_char(' ').unwrap();
    x.write_char('z').unwrap();
    assert_eq!(buf, r"x\\y\ \\\ z");
}
