use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};

use percent_encoding::{percent_decode_str, percent_encode, AsciiSet};
use url::Url;

use crate::error::Error;
use crate::SqliteConnectOptions;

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
        } else if !options.in_memory
            && database
                .strip_prefix("file%3Asqlx-in-memory-")
                .is_some_and(|seqno| !seqno.is_empty() && seqno.bytes().all(|b| b.is_ascii_digit()))
        {
            // `build_url()` percent-encodes the generated in-memory filename
            // (`file:sqlx-in-memory-N`); decode it back so that
            // `from_url(to_url_lossy())` round-trips it (and the
            // `mode=memory&cache=shared` query params set below).
            let seqno = database.strip_prefix("file%3Asqlx-in-memory-").unwrap();
            options.in_memory = true;
            options.shared_cache = true;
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
        // Percent-encode the entire filename as a single URL path segment.
        //
        // `Url::parse("sqlite://<filename>")` puts `<filename>` in the
        // authority (host) position, so any byte that is not valid in a
        // host, or that has structural meaning there (`:`, `@`, `[`, `]`,
        // `\`, `|`, `%`, ...), either fails to parse or is silently
        // reinterpreted (see https://github.com/transact-rs/sqlx/issues/4582).
        // WHATWG path normalization would also collapse `.`/`..` segments
        // and decode `%2e` forms, corrupting relative paths.
        //
        // Encoding the whole filename as one segment avoids both: the
        // encoded text contains only host-safe characters, `/` cannot
        // introduce segments for the parser to normalize, and
        // `from_db_and_params()` percent-decodes it back to the original
        // filename. This is intentionally *not* a WHATWG path; the text
        // after `sqlite://` is decoded by our own parser, not by `Url`.
        //
        // Keep the RFC 3986 unreserved characters plus the `sub-delims`
        // that are safe in a host (`!$&'()*+,;=`), so common filenames
        // stay readable: e.g. `test.db`, `data.db`, `a,b.db`.
        // Everything else is encoded, including `/`, `\\`, `:`, `@`,
        // `[`, `]`, `|`, `%`, `?`, `#`, and non-ASCII bytes.
        static FILENAME_ENCODE_SET: AsciiSet = percent_encoding::NON_ALPHANUMERIC
            .remove(b'-')
            .remove(b'.')
            .remove(b'_')
            .remove(b'~')
            .remove(b'!')
            .remove(b'$')
            .remove(b'&')
            .remove(b'\'')
            .remove(b'(')
            .remove(b')')
            .remove(b'*')
            .remove(b'+')
            .remove(b',')
            .remove(b';')
            .remove(b'=');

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
fn test_to_url_lossy_round_trips_filename() -> Result<(), Error> {
    use sqlx_core::connection::ConnectOptions;

    // Table from https://github.com/transact-rs/sqlx/issues/4582,
    // plus additional filenames exercising the same failure modes.
    let filenames = [
        ":memory:",
        r"C:\app\database.sqlite",
        "C:/app/database.sqlite",
        r"storage\app\database.sqlite",
        r"\\server\share\database.sqlite",
        "a|b.db",
        "[1].db",
        "a%41.db",
        "a b.db",
        "a?b#c.db",
        "a@b.db",
        "caf\u{e9}.db",
        "../db.sqlite",
        "a/./b.db",
        "a/../b.db",
        "/abs/path.db",
        "a//b.db",
    ];

    for filename in filenames {
        let options = SqliteConnectOptions::new().filename(filename);

        // Must not panic (previously: EmptyHost, InvalidPort,
        // InvalidDomainCharacter, InvalidIpv6Address).
        let url = options.to_url_lossy();

        let back = SqliteConnectOptions::from_url(&url)?;

        assert_eq!(
            back.get_filename(),
            options.get_filename(),
            "filename {filename:?} round-tripped via {url}"
        );
        assert_eq!(
            back.in_memory, options.in_memory,
            "in_memory for {filename:?}"
        );
        assert_eq!(
            back.read_only, options.read_only,
            "read_only for {filename:?}"
        );
        assert_eq!(
            back.create_if_missing, options.create_if_missing,
            "create_if_missing for {filename:?}"
        );
        assert_eq!(
            back.shared_cache, options.shared_cache,
            "shared_cache for {filename:?}"
        );
    }

    // The generated `file:sqlx-in-memory-N` filename is reserved: a literal
    // file with that name set via `.filename()` (with `in_memory == false`)
    // round-trips to the same filename but revives as an in-memory database,
    // because the two are indistinguishable in the encoded URL. The
    // important direction — a generated in-memory name round-tripping to
    // an in-memory database — is covered by `test_to_url_lossy_in_memory`.
    let literal = SqliteConnectOptions::new().filename("file:sqlx-in-memory-0");
    let back = SqliteConnectOptions::from_url(&literal.to_url_lossy())?;
    assert_eq!(back.get_filename(), literal.get_filename());
    assert!(back.in_memory);

    Ok(())
}

#[test]
fn test_to_url_lossy_in_memory() -> Result<(), Error> {
    use sqlx_core::connection::ConnectOptions;

    // The generated `file:sqlx-in-memory-N` filename contains a raw `:`,
    // which used to panic in `to_url_lossy()` (see #4327).
    let options: SqliteConnectOptions = "sqlite::memory:".parse()?;
    assert!(options.in_memory);

    let url = options.to_url_lossy();
    let back = SqliteConnectOptions::from_url(&url)?;

    assert_eq!(back.get_filename(), options.get_filename());
    assert!(back.in_memory);
    assert!(back.shared_cache);

    Ok(())
}
