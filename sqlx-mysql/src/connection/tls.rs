use crate::connection::{MySqlStream, Waiting};
use crate::error::Error;
use crate::net::tls::TlsConfig;
use crate::net::{tls, BufferedSocket, Socket, WithSocket};
use crate::options::SslOptions;
use crate::protocol::connect::SslRequest;
use crate::protocol::Capabilities;
use crate::{MySqlConnectOptions, MySqlSslMode};
use sqlx_core::net::tls::TlsConnector;
use std::collections::VecDeque;

struct MapStream {
    server_version: (u16, u16, u16),
    capabilities: Capabilities,
    sequence_id: u8,
    waiting: VecDeque<Waiting>,
}

pub(super) async fn maybe_upgrade<S: Socket>(
    mut stream: MySqlStream<S>,
    options: &MySqlConnectOptions,
) -> Result<MySqlStream, Error> {
    let server_supports_tls = stream.capabilities.contains(Capabilities::SSL);

    // https://www.postgresql.org/docs/12/libpq-ssl.html#LIBPQ-SSL-SSLMODE-STATEMENTS
    match options.ssl.options().ssl_mode {
        MySqlSslMode::Disabled => {
            // remove the SSL capability if SSL has been explicitly disabled
            stream.capabilities.remove(Capabilities::SSL);
            return Ok(stream.boxed_socket());
        }

        MySqlSslMode::Preferred => {
            if !tls::available() {
                // Client doesn't support TLS
                tracing::debug!("not performing TLS upgrade: TLS support not compiled in");
                // don't advertise the capability if not available
                stream.capabilities.remove(Capabilities::SSL);
                return Ok(stream.boxed_socket());
            }

            if !server_supports_tls {
                // Server doesn't support TLS
                tracing::debug!("not performing TLS upgrade: unsupported by server");
                return Ok(stream.boxed_socket());
            }
        }

        MySqlSslMode::Required | MySqlSslMode::VerifyIdentity | MySqlSslMode::VerifyCa => {
            tls::error_if_unavailable()?;

            if !server_supports_tls {
                // upgrade failed, die
                return Err(Error::Tls("server does not support TLS".into()));
            }
        }
    }

    let connector = options
        .ssl
        .get_connector_or_try_init(make_tls_connector)
        .await?;

    // Request TLS upgrade
    stream.write_packet(SslRequest {
        max_packet_size: super::MAX_PACKET_SIZE,
        charset: super::INITIAL_CHARSET,
    })?;

    stream.flush().await?;

    tls::handshake(
        stream.socket.into_inner(),
        options
            .tls_sni_servername
            .as_deref()
            .unwrap_or_else(|| options.host.stripped()),
        connector,
        MapStream {
            server_version: stream.server_version,
            capabilities: stream.capabilities,
            sequence_id: stream.sequence_id,
            waiting: stream.waiting,
        },
    )
    .await
}

async fn make_tls_connector(ssl_options: &SslOptions) -> Result<TlsConnector, Error> {
    #[cfg(feature = "_tls-rustls")]
    if let Some(config) = ssl_options.rustls_config.clone() {
        return Ok(tls::RustlsConnector { config }.into());
    }

    let accept_invalid_certs = match (ssl_options.ssl_mode, &ssl_options.ssl_ca) {
        (MySqlSslMode::VerifyCa | MySqlSslMode::VerifyIdentity, _) => false,
        // Similar to https://github.com/transact-rs/sqlx/issues/879
        // The behavior of `libmysqlclient` is identical, though it never uses system roots
        // by default: https://github.com/mysql/mysql-server/blob/4573da3722ad8cb3395b032b06f990226dd2db4d/vio/viosslfactories.cc#L492-L496
        (MySqlSslMode::Required, Some(_)) => false,
        // For `preferred` or `required` without a root CA,
        // an encrypted connection is better than a plaintext one.
        _ => true,
    };

    let accept_invalid_hostnames = !matches!(ssl_options.ssl_mode, MySqlSslMode::VerifyIdentity);

    let tls_config = TlsConfig {
        accept_invalid_certs,
        accept_invalid_hostnames,
        root_cert_path: ssl_options.ssl_ca.as_ref(),
        client_cert_path: ssl_options.ssl_client_cert.as_ref(),
        client_key_path: ssl_options.ssl_client_key.as_ref(),

        include_builtin_roots: ssl_options.include_builtin_roots,

        #[cfg(feature = "_tls-rustls")]
        rustls_crypto_provider: ssl_options.rustls_crypto_provider.as_ref(),
    };

    tls::connector(tls_config).await
}

impl WithSocket for MapStream {
    type Output = MySqlStream;

    async fn with_socket<S: Socket>(self, socket: S) -> Self::Output {
        MySqlStream {
            socket: BufferedSocket::new(Box::new(socket)),
            server_version: self.server_version,
            capabilities: self.capabilities,
            sequence_id: self.sequence_id,
            waiting: self.waiting,
            close_pending: Vec::new(),
            is_tls: true,
        }
    }
}
