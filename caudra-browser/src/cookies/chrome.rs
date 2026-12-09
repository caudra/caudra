//! The `Cookies` database of a Chrome-family profile: Chrome, Chromium, Edge or Brave. It is read
//! from a copy, never in place, so a running browser's lock never matters and the source is never
//! touched. A value Chrome encrypted is decrypted with the key the operating system keeps for the
//! browser: on Linux `v10` with Chrome's fixed key and `v11` with the Secret Service's, on macOS
//! `v10` with the Keychain's. Chrome's Windows encryption, app-bound or not, is not read.

use std::collections::HashMap;
use std::fs::OpenOptions;
#[cfg(unix)]
use std::fs::Permissions;
use std::io;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::num::NonZeroU32;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use aes::Aes128;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit};
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use ring::pbkdf2;
use rusqlite::config::DbConfig;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, Row};
use sha2::{Digest, Sha256};
use tempfile::{Builder, TempDir};
use zeroize::Zeroizing;

use super::{Cookie, CookieError, Entry, Partition, SameSite, Skip, open_regular};

const COOKIES_FILE: &str = "Cookies";
const NETWORK_DIRECTORY: &str = "Network";
const DEFAULT_PROFILE: &str = "Default";
/// SQLite's files beside a database, which a copy needs to read what the browser wrote last.
const COMPANIONS: [&str; 2] = ["-wal", "-journal"];
const COOKIES_QUERY: &str = "SELECT host_key, name, value, encrypted_value, path, expires_utc, is_secure, is_httponly, samesite, has_expires, is_persistent";
const COLUMNS_QUERY: &str = "SELECT name FROM pragma_table_info('cookies')";
/// The partition columns, and what stands in for each in a store that predates it.
const PARTITION_COLUMNS: [(&str, &str); 2] = [
    ("top_frame_site_key", "''"),
    ("has_cross_site_ancestor", "0"),
];
const VERSION_QUERY: &str = "SELECT value FROM meta WHERE key = 'version'";
/// From this database version on, Chrome puts the SHA-256 of the cookie's host key before each
/// value it encrypts.
const HASHED_SINCE: i64 = 24;
const HASH_BYTES: usize = 32;
/// Seconds from 1601-01-01, Chrome's epoch, to the Unix epoch.
const CHROME_EPOCH_OFFSET: f64 = 11_644_473_600.0;
const MICROSECONDS: f64 = 1_000_000.0;
const PREFIX_BYTES: usize = 3;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const V10: &[u8; PREFIX_BYTES] = b"v10";
#[cfg(target_os = "linux")]
const V11: &[u8; PREFIX_BYTES] = b"v11";
#[cfg(any(target_os = "linux", target_os = "macos", test))]
const SALT: &[u8] = b"saltysalt";
const IV: [u8; 16] = [b' '; 16];
const KEY_BYTES: usize = 16;
#[cfg(target_os = "linux")]
const LINUX_PASSWORD: &[u8] = b"peanuts";
#[cfg(any(target_os = "linux", test))]
const LINUX_ITERATIONS: NonZeroU32 = NonZeroU32::MIN;
#[cfg(any(target_os = "macos", test))]
const MAC_ITERATIONS: NonZeroU32 = NonZeroU32::new(1003).unwrap();
const SAME_SITE_NONE: i64 = 0;
const SAME_SITE_LAX: i64 = 1;
const SAME_SITE_STRICT: i64 = 2;
#[cfg(unix)]
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;
const UNSUPPORTED_NOTE: &str = "encrypted in a way Caudra cannot read on this system. Export them from the browser as cookies.txt or JSON and import that";

type Key = Zeroizing<[u8; KEY_BYTES]>;

/// The keys values of one encryption version may be under, and why the key store gave none.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos")),
    allow(dead_code, reason = "no key store is read here")
)]
struct Keys {
    keys: Vec<Key>,
    missing: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vendor {
    Chrome,
    Chromium,
    Brave,
    Edge,
}

impl Vendor {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const ALL: [Self; 4] = [Self::Chrome, Self::Chromium, Self::Brave, Self::Edge];

    /// The browser whose profile `path` is in, told by the directory it keeps profiles in.
    fn of(path: &Path) -> Option<Self> {
        let path = path.to_string_lossy().to_ascii_lowercase();
        [
            (Self::Brave, "brave"),
            (Self::Edge, "microsoft-edge"),
            (Self::Edge, "microsoft edge"),
            (Self::Chromium, "chromium"),
            (Self::Chrome, "chrome"),
        ]
        .into_iter()
        .find(|(_, marker)| path.contains(marker))
        .map(|(vendor, _)| vendor)
    }

    /// The key store entry that keeps the browser's key. Edge on Linux keeps Chromium's.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn label(self) -> &'static str {
        match self {
            Self::Chrome => "Chrome Safe Storage",
            Self::Chromium => "Chromium Safe Storage",
            Self::Brave => "Brave Safe Storage",
            #[cfg(target_os = "macos")]
            Self::Edge => "Microsoft Edge Safe Storage",
            #[cfg(target_os = "linux")]
            Self::Edge => "Chromium Safe Storage",
        }
    }
}

/// The `Cookies` file of the profile in `directory`, or of its `Default` profile when it is a
/// browser's user data directory.
pub(super) fn store_in(directory: &Path) -> Option<PathBuf> {
    [
        directory.join(NETWORK_DIRECTORY).join(COOKIES_FILE),
        directory.join(COOKIES_FILE),
        directory
            .join(DEFAULT_PROFILE)
            .join(NETWORK_DIRECTORY)
            .join(COOKIES_FILE),
        directory.join(DEFAULT_PROFILE).join(COOKIES_FILE),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// The cookies of `store` whose host `wanted` gives a domain for, each decrypted, and notes on
/// those that were not. Only a wanted cookie is decrypted, and a key store is asked only for a
/// key one of them needs.
pub(super) fn read(
    store: &Path,
    wanted: impl Fn(&str) -> Option<usize>,
) -> Result<(Vec<Entry>, Vec<String>), CookieError> {
    let (_copy, connection) = open_copy(store)?;
    let hashed = version(&connection) >= HASHED_SINCE;
    let vendor = Vendor::of(store);
    let mut keys: HashMap<[u8; PREFIX_BYTES], Option<Keys>> = HashMap::new();
    let mut missed: HashMap<[u8; PREFIX_BYTES], usize> = HashMap::new();
    let mut unsupported = 0;
    let mut entries = Vec::new();
    let mut statement = connection.prepare(&cookies_query(&connection)?)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let host_key: String = row.get(0)?;
        let (host, host_only) = Cookie::host_of(&host_key, true);
        let Some(domain) = wanted(&host) else {
            continue;
        };
        let encrypted: Vec<u8> = row.get(3)?;
        let value = match encrypted.split_first_chunk::<PREFIX_BYTES>() {
            None if encrypted.is_empty() => Ok(Zeroizing::new(row.get::<_, String>(2)?)),
            None => Err(Skip::Unsupported),
            Some((prefix, ciphertext)) => {
                match keys
                    .entry(*prefix)
                    .or_insert_with(|| keys_for(prefix, vendor))
                {
                    None => Err(Skip::Unsupported),
                    Some(found) => {
                        let hash: Option<[u8; HASH_BYTES]> =
                            hashed.then(|| Sha256::digest(host_key.as_bytes()).into());
                        let opened = decrypt(&found.keys, ciphertext, hash.as_ref());
                        if opened.is_none() && found.missing.is_some() {
                            *missed.entry(*prefix).or_default() += 1;
                        }
                        opened.ok_or(Skip::Undecryptable)
                    }
                }
            }
        };
        if value == Err(Skip::Unsupported) {
            unsupported += 1;
        }
        entries.push((
            domain,
            value.and_then(|value| cookie(row, host, host_only, value)),
        ));
    }
    let mut notes: Vec<String> = missed
        .into_iter()
        .filter_map(|(prefix, count)| {
            let missing = keys.get(&prefix)?.as_ref()?.missing.as_ref()?;
            Some(format!("Skipped {count} encrypted cookies: {missing}"))
        })
        .collect();
    if unsupported > 0 {
        notes.push(format!("Skipped {unsupported} cookies {UNSUPPORTED_NOTE}"));
    }
    Ok((entries, notes))
}

/// Copies `store`, and what SQLite keeps beside it, into an owner-only temporary directory that
/// goes with the first value, and opens the copy. On Windows the user's own temporary directory
/// keeps it to the user. The copy is another program's file, so its schema is never trusted: views
/// and triggers cannot call functions with side effects, and nothing can write through it.
fn open_copy(store: &Path) -> Result<(TempDir, Connection), CookieError> {
    let builder = &mut Builder::new();
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(PRIVATE_DIRECTORY_MODE));
    let directory = builder.tempdir().map_err(|error| CookieError::Read {
        path: store.to_owned(),
        error,
    })?;
    let copy = directory.path().join(COOKIES_FILE);
    copy_private(store, &copy)?;
    for companion in COMPANIONS {
        let beside = suffixed(store, companion);
        if beside.exists() {
            copy_private(&beside, &suffixed(&copy, companion))?;
        }
    }
    let connection = Connection::open(&copy)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    connection.pragma_update(None, "query_only", true)?;
    Ok((directory, connection))
}

/// Copies regular file `from` to a new owner-only file `to`.
fn copy_private(from: &Path, to: &Path) -> Result<(), CookieError> {
    let mut source = open_regular(from)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(PRIVATE_FILE_MODE);
    options
        .open(to)
        .and_then(|mut copy| io::copy(&mut source, &mut copy))
        .map_err(|error| CookieError::Read {
            path: from.to_owned(),
            error,
        })?;
    Ok(())
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// [`COOKIES_QUERY`] with the partition columns the store has.
fn cookies_query(connection: &Connection) -> rusqlite::Result<String> {
    let mut statement = connection.prepare(COLUMNS_QUERY)?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let partition = PARTITION_COLUMNS.map(|(column, missing)| {
        match columns.iter().any(|known| known == column) {
            true => column,
            false => missing,
        }
    });
    Ok(format!(
        "{COOKIES_QUERY}, {} FROM cookies",
        partition.join(", ")
    ))
}

/// The database's version, 0 when it names none.
fn version(connection: &Connection) -> i64 {
    match connection.query_row(VERSION_QUERY, [], |row| row.get::<_, Sql>(0)) {
        Ok(Sql::Integer(version)) => version,
        Ok(Sql::Text(version)) => version.parse().unwrap_or_default(),
        _ => 0,
    }
}

fn cookie(
    row: &Row<'_>,
    host: String,
    host_only: bool,
    value: Zeroizing<String>,
) -> Result<Cookie, Skip> {
    let read = || -> rusqlite::Result<Cookie> {
        let expires_utc: i64 = row.get(5)?;
        let flag = |index: usize| row.get::<_, i64>(index).map(|flag| flag != 0);
        let persistent = flag(9)? && flag(10)? && expires_utc > 0;
        let top_level_site: String = row.get(11)?;
        Ok(Cookie {
            name: row.get(1)?,
            value,
            host,
            host_only,
            path: row.get(4)?,
            secure: flag(6)?,
            http_only: flag(7)?,
            same_site: match row.get::<_, i64>(8)? {
                SAME_SITE_NONE => Some(SameSite::None),
                SAME_SITE_LAX => Some(SameSite::Lax),
                SAME_SITE_STRICT => Some(SameSite::Strict),
                _ => None,
            },
            expires: persistent.then(|| expires_utc as f64 / MICROSECONDS - CHROME_EPOCH_OFFSET),
            partition: match top_level_site.is_empty() {
                true => None,
                false => Some(Partition {
                    top_level_site,
                    cross_site_ancestor: flag(12)?,
                }),
            },
        })
    };
    read().map_err(|_| Skip::Unsupported)
}

/// Chrome's key from `password`.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn derive(password: &[u8], iterations: NonZeroU32) -> Key {
    let mut key = Zeroizing::new([0; KEY_BYTES]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA1,
        iterations,
        SALT,
        password,
        key.as_mut(),
    );
    key
}

/// `ciphertext` decrypted with the first of `keys` that opens it: its padding holds, it starts
/// with `hash` where one is given, and the rest is text.
fn decrypt(
    keys: &[Key],
    ciphertext: &[u8],
    hash: Option<&[u8; HASH_BYTES]>,
) -> Option<Zeroizing<String>> {
    keys.iter().find_map(|key| {
        let mut buffer = Zeroizing::new(ciphertext.to_vec());
        let key: &[u8; KEY_BYTES] = key;
        let plain = cbc::Decryptor::<Aes128>::new(key.into(), &IV.into())
            .decrypt_padded::<Pkcs7>(&mut buffer)
            .ok()?;
        let plain = match hash {
            Some(hash) => plain.strip_prefix(hash.as_slice())?,
            None => plain,
        };
        str::from_utf8(plain)
            .ok()
            .map(|text| Zeroizing::new(text.to_owned()))
    })
}

/// The keys the values that start with `prefix` may be under on Linux: Chrome's fixed one or the
/// one the Secret Service keeps, each also tried empty as Chrome does without a key store.
#[cfg(target_os = "linux")]
fn keys_for(prefix: &[u8; PREFIX_BYTES], vendor: Option<Vendor>) -> Option<Keys> {
    let empty = derive(b"", LINUX_ITERATIONS);
    match prefix {
        V10 => Some(Keys {
            keys: vec![derive(LINUX_PASSWORD, LINUX_ITERATIONS), empty],
            missing: None,
        }),
        V11 => Some(match keyring::passwords(vendor) {
            Ok(passwords) => Keys {
                keys: passwords
                    .iter()
                    .map(|password| derive(password, LINUX_ITERATIONS))
                    .chain([empty])
                    .collect(),
                missing: None,
            },
            Err(reason) => Keys {
                keys: vec![empty],
                missing: Some(reason),
            },
        }),
        _ => None,
    }
}

/// The key the values that start with `prefix` are under on macOS: the Keychain's.
#[cfg(target_os = "macos")]
fn keys_for(prefix: &[u8; PREFIX_BYTES], vendor: Option<Vendor>) -> Option<Keys> {
    (prefix == V10).then(|| match keychain(vendor) {
        Ok(password) => Keys {
            keys: vec![derive(&password, MAC_ITERATIONS)],
            missing: None,
        },
        Err(reason) => Keys {
            keys: Vec::new(),
            missing: Some(reason),
        },
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn keys_for(_prefix: &[u8; PREFIX_BYTES], _vendor: Option<Vendor>) -> Option<Keys> {
    None
}

/// The browser's password from the Keychain, which asks the user whether Caudra may read it.
/// Without a known browser, each browser's entry in turn.
#[cfg(target_os = "macos")]
fn keychain(vendor: Option<Vendor>) -> Result<Zeroizing<Vec<u8>>, String> {
    use std::process::Command;

    const SECURITY: &str = "security";
    const FIND: [&str; 3] = ["find-generic-password", "-w", "-s"];
    const NO_ENTRY: &str = "the Keychain gave no key";

    let vendors = vendor.map_or_else(|| Vendor::ALL.to_vec(), |vendor| vec![vendor]);
    let mut refused = String::new();
    for vendor in vendors {
        let output = Command::new(SECURITY)
            .args(FIND)
            .arg(vendor.label())
            .output()
            .map_err(|error| format!("{NO_ENTRY}: {error}"))?;
        let mut password = Zeroizing::new(output.stdout);
        if output.status.success() {
            while password.last().is_some_and(u8::is_ascii_whitespace) {
                password.pop();
            }
            return Ok(password);
        }
        refused = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    }
    Err(format!("{NO_ENTRY}: {refused}"))
}

#[cfg(target_os = "linux")]
mod keyring {
    use std::collections::HashMap;

    use secret_service::EncryptionType;
    use secret_service::blocking::SecretService;
    use zeroize::Zeroizing;

    use super::Vendor;

    const SCHEMA_ATTRIBUTE: &str = "xdg:schema";
    /// The schemas Chromium keeps its key under, newest first.
    const SCHEMAS: [&str; 2] = [
        "chrome_libsecret_os_crypt_password_v2",
        "chrome_libsecret_os_crypt_password",
    ];
    const UNAVAILABLE: &str = "the Secret Service gave no key";
    const NO_ENTRY: &str = "it keeps none for a Chrome-family browser";

    /// The passwords the Secret Service keeps for Chrome-family browsers, `vendor`'s first.
    /// Unlocking a locked one may ask the user.
    pub(super) fn passwords(vendor: Option<Vendor>) -> Result<Vec<Zeroizing<Vec<u8>>>, String> {
        let failed = |error: secret_service::Error| format!("{UNAVAILABLE}: {error}");
        let service = SecretService::connect(EncryptionType::Dh).map_err(failed)?;
        let mut order = Vendor::ALL.to_vec();
        if let Some(vendor) = vendor {
            order.retain(|other| *other != vendor);
            order.insert(0, vendor);
        }
        let mut found = Vec::new();
        for schema in SCHEMAS {
            let items = service
                .search_items(HashMap::from([(SCHEMA_ATTRIBUTE, schema)]))
                .map_err(failed)?;
            if !items.locked.is_empty() {
                let locked: Vec<_> = items.locked.iter().collect();
                if let Err(error) = service.unlock_all(&locked) {
                    tracing::debug!(%error, "the Secret Service kept a browser's key locked");
                }
            }
            for item in items.unlocked.iter().chain(&items.locked) {
                let Some(rank) = item.get_label().ok().and_then(|label| {
                    order
                        .iter()
                        .position(|vendor| vendor.label() == label.as_str())
                }) else {
                    continue;
                };
                if let Ok(secret) = item.get_secret() {
                    found.push((rank, Zeroizing::new(secret)));
                }
            }
        }
        if found.is_empty() {
            return Err(format!("{UNAVAILABLE}: {NO_ENTRY}"));
        }
        found.sort_by_key(|(rank, _)| *rank);
        Ok(found.into_iter().map(|(_, secret)| secret).collect())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    #[cfg(unix)]
    use std::process::Command;

    use rusqlite::{Connection, params};
    use tempfile::TempDir;
    use test_case::test_case;
    use zeroize::Zeroizing;

    #[cfg(unix)]
    use super::open_copy;
    use super::{
        COOKIES_FILE, HASH_BYTES, Key, LINUX_ITERATIONS, MAC_ITERATIONS, Vendor, decrypt, derive,
        read, store_in,
    };
    #[cfg(unix)]
    use crate::cookies::CookieError;
    use crate::cookies::{Cookie, Partition, SameSite, Skip};

    const SCHEMA: &str = "CREATE TABLE meta (key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
        CREATE TABLE cookies (creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL, top_frame_site_key TEXT NOT NULL DEFAULT '',
        name TEXT NOT NULL, value TEXT NOT NULL, encrypted_value BLOB NOT NULL DEFAULT '', path TEXT NOT NULL,
        expires_utc INTEGER NOT NULL, is_secure INTEGER NOT NULL, is_httponly INTEGER NOT NULL,
        last_access_utc INTEGER NOT NULL DEFAULT 0, has_expires INTEGER NOT NULL DEFAULT 1,
        is_persistent INTEGER NOT NULL DEFAULT 1, priority INTEGER NOT NULL DEFAULT 1,
        samesite INTEGER NOT NULL DEFAULT -1, source_scheme INTEGER NOT NULL DEFAULT 0);";
    const INSERT: &str = "INSERT INTO cookies (creation_utc, host_key, name, value, encrypted_value, path, expires_utc, is_secure, is_httponly, samesite, has_expires, is_persistent) VALUES (0, ?1, ?2, ?3, ?4, '/', ?5, ?6, 1, ?7, ?8, ?8)";
    const SET_VERSION: &str = "INSERT INTO meta (key, value) VALUES ('version', ?1)";
    const PARTITION: &str = "UPDATE cookies SET top_frame_site_key = ?1";
    const TOP_LEVEL_SITE: &str = "https://example.org";
    /// PBKDF2-HMAC-SHA1 over `saltysalt`, from Python's `hashlib.pbkdf2_hmac`.
    const PEANUTS_KEY: &str = "fd621fe5a2b402539dfa147ca9272778";
    const EMPTY_KEY: &str = "d0d0ec9c7d77d43ac54187fa4818d17f";
    const KEYRING_PASSWORD: &[u8] = b"secret-key";
    const KEYRING_KEY: &str = "37c3e7e399c3e335cbf71aaba2a7932d";
    const KEYCHAIN_PASSWORD: &[u8] = b"mac-secret";
    const KEYCHAIN_KEY: &str = "ed08e8905b276856fba87bdcdfd1c809";
    /// AES-128-CBC with 16 spaces as the IV, from `openssl enc`.
    const SESSION_ONE: &str = "5affa7f932073bffd2c867a69edd4402";
    /// SHA-256 of `.example.com` followed by `hashed-value`.
    const HASHED_VALUE: &str = "1bb654833fa6f8a731528db92d657dc37c87544a81ba7875d0681273543b4e4f6dfeb60a12d0f5196d391083ed79c424";
    const EXAMPLE_HASH: &str = "1496295b2be8c88d729a34163e6885b0470833c34e8b5b53c370a9f5dbb77009";
    const FROM_KEYRING: &str = "4efa24d6f12fd256ac7cfe2bb4c77e36";
    const FROM_KEYCHAIN: &str = "f1007223f3ec60ac8d25003f0b0c31df";
    /// 2030-01-01 in Chrome's microseconds since 1601, and in Unix seconds.
    const EXPIRES_UTC: i64 = 13_537_929_600_000_000;
    const EXPIRES_UNIX: f64 = 1_893_456_000.0;
    /// Opens under neither of Chrome's Linux keys.
    #[cfg(target_os = "linux")]
    const UNREADABLE: &str = "42424242424242424242424242424242";

    struct Row {
        host: &'static str,
        name: &'static str,
        value: &'static str,
        encrypted: Vec<u8>,
        expires_utc: i64,
        secure: bool,
        same_site: i64,
    }

    fn row(host: &'static str, name: &'static str, encrypted: Vec<u8>) -> Row {
        Row {
            host,
            name,
            value: "",
            encrypted,
            expires_utc: 0,
            secure: false,
            same_site: -1,
        }
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    fn prefixed(prefix: &[u8], ciphertext: &str) -> Vec<u8> {
        [prefix, &hex(ciphertext)].concat()
    }

    fn key(text: &str) -> Key {
        Zeroizing::new(hex(text).try_into().unwrap())
    }

    /// A Chrome `Cookies` database of `version` holding `rows`, in a profile directory.
    fn store(version: i64, rows: &[Row]) -> (TempDir, PathBuf) {
        let profile = TempDir::new().unwrap();
        let path = profile.path().join(COOKIES_FILE);
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection
            .execute(SET_VERSION, params![version.to_string()])
            .unwrap();
        for row in rows {
            connection
                .execute(
                    INSERT,
                    params![
                        row.host,
                        row.name,
                        row.value,
                        row.encrypted,
                        row.expires_utc,
                        row.secure,
                        row.same_site,
                        row.expires_utc > 0
                    ],
                )
                .unwrap();
        }
        (profile, path)
    }

    fn wanted(host: &str) -> Option<usize> {
        (host == "example.com" || host.ends_with(".example.com")).then_some(0)
    }

    #[test_case(b"peanuts", PEANUTS_KEY ; "linux_fixed_password")]
    #[test_case(b"", EMPTY_KEY ; "empty_password")]
    #[test_case(KEYRING_PASSWORD, KEYRING_KEY ; "keyring_password")]
    fn a_linux_key_is_pbkdf2_with_one_iteration(password: &[u8], expected: &str) {
        assert_eq!(*derive(password, LINUX_ITERATIONS), *key(expected));
    }

    #[test]
    fn a_mac_key_is_pbkdf2_with_1003_iterations() {
        assert_eq!(
            *derive(KEYCHAIN_PASSWORD, MAC_ITERATIONS),
            *key(KEYCHAIN_KEY)
        );
    }

    #[test_case(PEANUTS_KEY, SESSION_ONE, "session-one" ; "v10_on_linux")]
    #[test_case(KEYRING_KEY, FROM_KEYRING, "from-keyring" ; "v11_on_linux")]
    #[test_case(KEYCHAIN_KEY, FROM_KEYCHAIN, "from-keychain" ; "v10_on_macos")]
    fn a_value_decrypts_with_its_key(key_hex: &str, ciphertext: &str, expected: &str) {
        let keys = [key(EMPTY_KEY), key(key_hex)];

        let opened = decrypt(&keys, &hex(ciphertext), None);

        assert_eq!(opened.as_deref().map(String::as_str), Some(expected));
    }

    #[test]
    fn a_hashed_value_opens_only_under_its_hosts_hash() {
        let keys = [key(PEANUTS_KEY)];
        let hash: [u8; HASH_BYTES] = hex(EXAMPLE_HASH).try_into().unwrap();

        let opened = decrypt(&keys, &hex(HASHED_VALUE), Some(&hash));
        let elsewhere = decrypt(&keys, &hex(HASHED_VALUE), Some(&[0; HASH_BYTES]));

        assert_eq!(opened.as_deref().map(String::as_str), Some("hashed-value"));
        assert_eq!(elsewhere, None);
    }

    #[test]
    fn a_wrong_key_opens_nothing() {
        assert_eq!(decrypt(&[key(KEYRING_KEY)], &hex(SESSION_ONE), None), None);
    }

    #[test_case("/home/me/.config/google-chrome/Default", Some(Vendor::Chrome) ; "chrome_on_linux")]
    #[test_case("/home/me/.config/chromium/Profile 1", Some(Vendor::Chromium) ; "chromium")]
    #[test_case("/home/me/.config/BraveSoftware/Brave-Browser/Default", Some(Vendor::Brave) ; "brave")]
    #[test_case("/Users/me/Library/Application Support/Microsoft Edge/Default", Some(Vendor::Edge) ; "edge_on_macos")]
    #[test_case("/tmp/copy", None ; "unknown")]
    fn the_browser_is_told_by_its_directory(path: &str, expected: Option<Vendor>) {
        assert_eq!(Vendor::of(Path::new(path)), expected);
    }

    #[test]
    fn a_profile_or_its_user_data_directory_names_the_store() {
        let profile = TempDir::new().unwrap();
        let network = profile.path().join("Default").join("Network");
        fs::create_dir_all(&network).unwrap();
        fs::write(network.join(COOKIES_FILE), b"").unwrap();

        assert_eq!(store_in(profile.path()), Some(network.join(COOKIES_FILE)));
        assert_eq!(
            store_in(&profile.path().join("Default")),
            Some(network.join(COOKIES_FILE))
        );
        assert_eq!(store_in(&network.join(COOKIES_FILE)), None);
    }

    #[test]
    fn plain_values_read_with_their_attributes_and_unreadable_ones_are_skipped() {
        let (_profile, path) = store(
            23,
            &[
                Row {
                    value: "plain-value",
                    expires_utc: EXPIRES_UTC,
                    secure: true,
                    same_site: 1,
                    ..row(".example.com", "plain", Vec::new())
                },
                Row {
                    value: "session-value",
                    ..row("app.example.com", "session", Vec::new())
                },
                row("example.com", "bound", prefixed(b"v20", SESSION_ONE)),
                row("example.org", "elsewhere", Vec::new()),
            ],
        );

        let (entries, notes) = read(&path, wanted).unwrap();

        assert_eq!(
            entries,
            [
                (
                    0,
                    Ok(Cookie {
                        name: "plain".to_owned(),
                        value: Zeroizing::new("plain-value".to_owned()),
                        host: "example.com".to_owned(),
                        host_only: false,
                        path: "/".to_owned(),
                        secure: true,
                        http_only: true,
                        same_site: Some(SameSite::Lax),
                        expires: Some(EXPIRES_UNIX),
                        partition: None,
                    })
                ),
                (
                    0,
                    Ok(Cookie {
                        name: "session".to_owned(),
                        value: Zeroizing::new("session-value".to_owned()),
                        host: "app.example.com".to_owned(),
                        host_only: true,
                        path: "/".to_owned(),
                        secure: false,
                        http_only: true,
                        same_site: None,
                        expires: None,
                        partition: None,
                    })
                ),
                (0, Err(Skip::Unsupported)),
            ]
        );
        assert_eq!(notes.len(), 1, "{notes:?}");
    }

    #[test]
    fn a_partitioned_cookie_keeps_its_top_level_site() {
        let (_profile, path) = store(23, &[row(".example.com", "cut", Vec::new())]);
        Connection::open(&path)
            .unwrap()
            .execute(PARTITION, params![TOP_LEVEL_SITE])
            .unwrap();

        let (entries, _) = read(&path, wanted).unwrap();

        let partitions: Vec<Option<Partition>> = entries
            .into_iter()
            .map(|(_, read)| read.unwrap().partition)
            .collect();
        assert_eq!(
            partitions,
            [Some(Partition {
                top_level_site: TOP_LEVEL_SITE.to_owned(),
                cross_site_ancestor: false,
            })]
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_copy_is_the_owners_alone_and_a_fifo_is_refused() {
        let (_profile, path) = store(23, &[row(".example.com", "plain", Vec::new())]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let (copy, _connection) = open_copy(&path).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        assert_eq!(mode(copy.path()), 0o700);
        assert_eq!(mode(&copy.path().join(COOKIES_FILE)), 0o600);

        let fifo = copy.path().join("fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(matches!(open_copy(&fifo), Err(CookieError::NotFile(_))));
    }

    #[test]
    fn the_source_is_never_touched() {
        let (profile, path) = store(23, &[row(".example.com", "plain", Vec::new())]);
        let before = fs::read(&path).unwrap();

        read(&path, wanted).unwrap();

        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test_case(23, prefixed(b"v10", SESSION_ONE), Ok("session-one") ; "v10")]
    #[test_case(24, prefixed(b"v10", HASHED_VALUE), Ok("hashed-value") ; "v10_after_the_host_hash")]
    #[test_case(24, prefixed(b"v10", SESSION_ONE), Err(Skip::Undecryptable) ; "v10_without_the_host_hash")]
    #[test_case(23, prefixed(b"v10", UNREADABLE), Err(Skip::Undecryptable) ; "v10_under_another_key")]
    fn a_linux_v10_value_decrypts_with_chromes_fixed_key(
        version: i64,
        encrypted: Vec<u8>,
        expected: Result<&str, Skip>,
    ) {
        let (_profile, path) = store(version, &[row(".example.com", "sid", encrypted)]);

        let (entries, _) = read(&path, wanted).unwrap();

        let read: Vec<Result<String, Skip>> = entries
            .into_iter()
            .map(|(_, read)| read.map(|cookie| cookie.value.to_string()))
            .collect();
        assert_eq!(read, [expected.map(str::to_owned)]);
    }
}
