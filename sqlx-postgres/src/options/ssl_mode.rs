use crate::error::Error;
use std::str::FromStr;

/// Options for controlling the level of protection provided for PostgreSQL SSL connections.
///
/// It is used by the [`ssl_mode`](super::PgConnectOptions::ssl_mode) method.
#[derive(Debug, Clone, Copy, Default)]
pub enum PgSslMode {
    /// Only try a non-SSL (plaintext) connection.
    Disable,

    /// Alias of `Prefer`. Exists only for compatibility with `sslmode=allow` URLs.
    ///
    /// # Note: `libpq` Behavior Not Implemented
    /// As currently implemented, this functions the same as `Prefer` (try TLS, then plaintext).
    /// If plaintext is preferred for testing, use `Disable` instead.
    ///
    /// Modern applications should default to `Prefer` or stronger if SSL/TLS is desired.
    /// There is little reason to implement this option as it was designed.
    Allow,

    /// First try an SSL connection; if that fails, try a non-SSL (plaintext) connection.
    ///
    /// This is the default if no other mode is specified.
    ///
    /// The server root certificate is not verified since a failure would just fall back to a
    /// plaintext connection to the same host anyway.
    #[default]
    Prefer,

    /// Only try an SSL connection. If a root CA file is present, verify the connection
    /// in the same way as if `VerifyCa` was specified.
    Require,

    /// Only try an SSL connection, and verify that the server certificate is issued by a
    /// trusted certificate authority (CA).
    VerifyCa,

    /// Only try an SSL connection; verify that the server certificate is issued by a trusted
    /// CA and that the requested server host name matches that in the certificate.
    VerifyFull,
}

impl FromStr for PgSslMode {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Ok(match &*s.to_ascii_lowercase() {
            "disable" => PgSslMode::Disable,
            "allow" => PgSslMode::Allow,
            "prefer" => PgSslMode::Prefer,
            "require" => PgSslMode::Require,
            "verify-ca" => PgSslMode::VerifyCa,
            "verify-full" => PgSslMode::VerifyFull,

            _ => {
                return Err(Error::Configuration(
                    format!("unknown value {s:?} for `ssl_mode`").into(),
                ));
            }
        })
    }
}
