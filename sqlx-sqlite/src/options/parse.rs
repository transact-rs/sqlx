use crate::net::tls;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::error::Error;
use crate::SqliteConnectOptions;
use percent_encoding::{percent_decode_str, percent_encode, AsciiSet};
use url::Url;

// https://www.sqlite.org/uri.html

static IN_MEMORY_DB_SEQ: AtomicUsize = AtomicUsize::new(0);

impl SqliteConnectOptions {
    pub(crate) fn from_db_and_params(database: &str, params: Option<&str>) -> Result<Self, Error> {
        let mut options = Self::default();

        if database == ":memory:" {
            options.in_memory = true;
            options.shared_cache = true;
            let seqno = IN_MEMORY_DB_SEQ.fetch_add(1, Ordering::Relaxed);
            options.filename = Cow::Owned(PathBuf::from(format!("file:sqlx-in-memory-{seqno}")));
        } else {
            // % decode to allow for `?` or `#` in the filename
            options.filename = Cow::Owned(
                Path::new(
                    &*percent_decode_str(database)
                        .decode_utf8()
                        .map_err(Error::config)?,
                )
                .to_path_buf(),
            );
        }

        if let Some(params) = params {
            for (key, value) in url::form_urlencoded::parse(params.as_bytes()) {
                match &*key {
                    // The mode query parameter determines if the new database is opened read-only,
                    // read-write, read-write and created if it does not exist, or that the
                    // database is a pure in-memory database that never interacts with disk,
                    // respectively.
                    "mode" => {
                        match &*value {
                            "ro" => {
                                options.read_only = true;
                            }

                            // default
                            "rw" => {}

                            "rwc" => {
                                options.create_if_missing = true;
                            }

                            "memory" => {
                                options.in_memory = true;
                                options.shared_cache = true;
                            }

                            _ => {
                                return Err(Error::Configuration(
                                    format!("unknown value {value:?} for `mode`").into(),
                                ));
                            }
                        }
                    }

                    // The cache query parameter specifies the cache behaviour across multiple
                    // connections to the same database within the process. A shared cache is
                    // essential for persisting data across connections to an in-memory database.
                    "cache" => match &*value {
                        "private" => {
                            options.shared_cache = false;
                        }

                        "shared" => {
                            options.shared_cache = true;
                        }

                        _ => {
                            return Err(Error::Configuration(
                                format!("unknown value {value:?} for `cache`").into(),
                            ));
                        }
                    },

                    "immutable" => match &*value {
                        "true" | "1" => {
                            options.immutable = true;
                        }
                        "false" | "0" => {
                            options.immutable = false;
                        }
                        _ => {
                            return Err(Error::Configuration(
                                format!("unknown value {value:?} for `immutable`").into(),
                            ));
                        }
                    },

                    "vfs" => options.vfs = Some(Cow::Owned(value.into_owned())),

                    // Ignore `danger-custom-rustls-config=true` because TLS is irrelevant.
                    // This may be included by `AnyConnectOptions::to_url_lossy()`.
                    tls::DANGER_CUSTOM_RUSTLS_CONFIG => (),

                    _ => {
                        return Err(Error::Configuration(
                            format!("unknown query parameter `{key}` while parsing connection URL")
                                .into(),
                        ));
                    }
                }
            }
        }

        Ok(options)
    }

    pub(crate) fn build_url(&self) -> Url {
        // WHATWG path-percent-encode set plus `%` (to avoid double-decoding in `from_db_and_params`)
        // and authority / forbidden host code points (the leading filename segment sits in the
        // `sqlite://` opaque-host position).
        // https://url.spec.whatwg.org/#path-percent-encode-set
        // https://url.spec.whatwg.org/#forbidden-host-code-point
        static FILENAME_ENCODE_SET: AsciiSet = percent_encoding::CONTROLS
            .add(b' ')
            .add(b'"')
            .add(b'#')
            .add(b'%')
            .add(b':')
            .add(b'<')
            .add(b'>')
            .add(b'?')
            .add(b'@')
            .add(b'[')
            .add(b'\\')
            .add(b']')
            .add(b'^')
            .add(b'`')
            .add(b'{')
            .add(b'|')
            .add(b'}');

        let filename_encoded = percent_encode(
            self.filename.as_os_str().as_encoded_bytes(),
            &FILENAME_ENCODE_SET,
        );

        let mut url = Url::parse(&format!("sqlite://{filename_encoded}"))
            .expect("BUG: generated un-parseable URL");

        let mode = match (self.in_memory, self.create_if_missing, self.read_only) {
            (true, _, _) => "memory",
            (false, true, _) => "rwc",
            (false, false, true) => "ro",
            (false, false, false) => "rw",
        };
        url.query_pairs_mut().append_pair("mode", mode);

        let cache = match self.shared_cache {
            true => "shared",
            false => "private",
        };
        url.query_pairs_mut().append_pair("cache", cache);

        if self.immutable {
            url.query_pairs_mut().append_pair("immutable", "true");
        }

        if let Some(vfs) = &self.vfs {
            url.query_pairs_mut().append_pair("vfs", vfs);
        }

        url
    }
}

impl FromStr for SqliteConnectOptions {
    type Err = Error;

    fn from_str(mut url: &str) -> Result<Self, Self::Err> {
        // remove scheme from the URL
        url = url
            .trim_start_matches("sqlite://")
            .trim_start_matches("sqlite:");

        let mut database_and_params = url.splitn(2, '?');

        let database = database_and_params.next().unwrap_or_default();
        let params = database_and_params.next();

        Self::from_db_and_params(database, params)
    }
}

#[test]
fn test_parse_in_memory() -> Result<(), Error> {
    let options: SqliteConnectOptions = "sqlite::memory:".parse()?;
    assert!(options.in_memory);
    assert!(options.shared_cache);

    let options: SqliteConnectOptions = "sqlite://?mode=memory".parse()?;
    assert!(options.in_memory);
    assert!(options.shared_cache);

    let options: SqliteConnectOptions = "sqlite://:memory:".parse()?;
    assert!(options.in_memory);
    assert!(options.shared_cache);

    let options: SqliteConnectOptions = "sqlite://?mode=memory&cache=private".parse()?;
    assert!(options.in_memory);
    assert!(!options.shared_cache);

    Ok(())
}

#[test]
fn test_parse_read_only() -> Result<(), Error> {
    let options: SqliteConnectOptions = "sqlite://a.db?mode=ro".parse()?;
    assert!(options.read_only);
    assert_eq!(&*options.filename.to_string_lossy(), "a.db");

    Ok(())
}

#[test]
fn test_parse_shared_in_memory() -> Result<(), Error> {
    let options: SqliteConnectOptions = "sqlite://a.db?cache=shared".parse()?;
    assert!(options.shared_cache);
    assert_eq!(&*options.filename.to_string_lossy(), "a.db");

    Ok(())
}

#[test]
fn it_returns_the_parsed_url() -> Result<(), Error> {
    let url = "sqlite://test.db?mode=rw&cache=shared";
    let options: SqliteConnectOptions = url.parse()?;

    let expected_url = Url::parse(url).unwrap();
    assert_eq!(options.build_url(), expected_url);

    Ok(())
}

#[test]
fn test_build_url_round_trips_special_filenames() -> Result<(), Error> {
    use sqlx_core::connection::ConnectOptions;

    let filenames = [
        r"C:\app\database.sqlite",
        "C:/app/database.sqlite",
        r"storage\app\database.sqlite",
        r"\\server\share\database.sqlite",
        "a|b.db",
        "[1].db",
        "a%41.db",
        "a@b.db",
        "foo@",
        "a^b.db",
        "foo:0080/bar.db",
        "C:/app/Database.sqlite",
        "MyDB.sqlite",
        "sqlite:foo.db",
        "sqlite://foo.db",
        "/tmp/test.db",
        "dir/café 100%/데이터.db",
    ];

    let mut failures = Vec::new();
    for name in filenames {
        let options = SqliteConnectOptions::new().filename(name);
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| options.to_url_lossy()));
        match result {
            Ok(url) => match SqliteConnectOptions::from_url(&url) {
                Ok(parsed) => {
                    if parsed.filename.as_ref() != Path::new(name) {
                        failures.push(format!(
                            "{name:?}: url={url} round-tripped to {:?}",
                            parsed.filename
                        ));
                    }
                }
                Err(err) => failures.push(format!("{name:?}: from_url({url}) failed: {err}")),
            },
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("panic");
                failures.push(format!("{name:?}: panicked: {msg}"));
            }
        }
    }

    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    Ok(())
}

#[test]
fn test_build_url_round_trips_in_memory() -> Result<(), Error> {
    use sqlx_core::connection::ConnectOptions;

    let default_opts = SqliteConnectOptions::new();
    let default_url = default_opts.to_url_lossy();
    let default_parsed = SqliteConnectOptions::from_url(&default_url)?;
    assert_eq!(default_parsed.filename, default_opts.filename);
    assert_eq!(default_parsed.in_memory, default_opts.in_memory);
    assert_eq!(default_parsed.shared_cache, default_opts.shared_cache);

    let mem_opts = SqliteConnectOptions::from_str("sqlite::memory:")?;
    let mem_url = mem_opts.to_url_lossy();
    let mem_parsed = SqliteConnectOptions::from_url(&mem_url)?;
    assert_eq!(mem_parsed.filename, mem_opts.filename);
    assert_eq!(mem_parsed.in_memory, mem_opts.in_memory);
    assert_eq!(mem_parsed.shared_cache, mem_opts.shared_cache);

    Ok(())
}

#[test]
fn test_build_url_round_trips_printable_ascii() -> Result<(), Error> {
    use sqlx_core::connection::ConnectOptions;

    let mut failures = Vec::new();
    for byte in 0x20u8..=0x7Eu8 {
        if matches!(byte, b'/' | b'.') {
            continue;
        }
        let ch = byte as char;
        for name in [
            format!("{ch}"),
            format!("a{ch}b.db"),
            format!("dir/a{ch}b.db"),
        ] {
            let options = SqliteConnectOptions::new().filename(&name);
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| options.to_url_lossy()));
            match result {
                Ok(url) => match SqliteConnectOptions::from_url(&url) {
                    Ok(parsed) => {
                        if parsed.filename.as_ref() != Path::new(&name) {
                            failures.push(format!(
                                "{name:?}: url={url} round-tripped to {:?}",
                                parsed.filename
                            ));
                        }
                    }
                    Err(err) => failures.push(format!("{name:?}: from_url({url}) failed: {err}")),
                },
                Err(payload) => {
                    let msg = payload
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| payload.downcast_ref::<&str>().copied())
                        .unwrap_or("panic");
                    failures.push(format!("{name:?}: panicked: {msg}"));
                }
            }
        }
    }

    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    Ok(())
}
