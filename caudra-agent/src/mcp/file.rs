//! An `mcp.toml` as written, for readers that must not see what its
//! references expand to, and edits of one server of the global file that keep
//! the rest of it, its comments and the values a writer leaves alone as they
//! are. Each edit names the revision it was read at and commits only while the
//! file still holds it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use caudra_config::atomic_file::{self, AtomicFileError, Locking};
use caudra_config::config_version::CONFIG_VERSION_KEY;
use caudra_config::mcp::{MCP_FORMAT, MCP_VERSION};
use caudra_config::migration::{self, MigrationError};
use caudra_config::toml_document::set_value;
use caudra_storage::private_file::FileRevision;
use thiserror::Error;
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, Value};

use super::config::{McpConfig, RawServerConfig};

const SERVERS_KEY: &str = "mcp";
const ENABLED_KEY: &str = "enabled";
const TIMEOUT_KEY: &str = "timeout";
const COMMAND_KEY: &str = "command";
const ENVIRONMENT_KEY: &str = "environment";
const URL_KEY: &str = "url";
const HEADERS_KEY: &str = "headers";
const OAUTH_KEY: &str = "oauth";
const CLIENT_ID_KEY: &str = "client_id";
const CLIENT_SECRET_KEY: &str = "client_secret";
const CALLBACK_PORT_KEY: &str = "callback_port";
const CALLBACK_PATH_KEY: &str = "callback_path";
const CALLBACK_HOSTNAME_KEY: &str = "callback_hostname";
const STDIO_KEYS: [&str; 2] = [COMMAND_KEY, ENVIRONMENT_KEY];
const HTTP_KEYS: [&str; 3] = [URL_KEY, HEADERS_KEY, OAUTH_KEY];

#[derive(Debug, Error)]
pub enum McpFileError {
    #[error(transparent)]
    File(#[from] AtomicFileError),
    #[error(transparent)]
    Format(#[from] MigrationError),
    #[error("{} is not valid UTF-8", .0.display())]
    NotUnicode(PathBuf),
    #[error("{} does not parse: {reason}", path.display())]
    Invalid { path: PathBuf, reason: String },
    #[error("the file changed since it was read")]
    Stale,
    #[error("no server is named {0}")]
    Unknown(String),
    #[error("{field} of {server} has no {name} to keep")]
    NothingToKeep {
        server: String,
        field: &'static str,
        name: String,
    },
}

/// A value a writer never reads back: one it leaves as written, or a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Secret {
    Keep,
    Set(String),
}

/// One server as a writer replaces it. Every key it does not name goes.
#[derive(Debug, Clone)]
pub struct ServerEdit {
    pub enabled: bool,
    pub timeout: Option<u64>,
    pub transport: TransportEdit,
}

#[derive(Debug, Clone)]
pub enum TransportEdit {
    Stdio {
        command: Vec<String>,
        environment: BTreeMap<String, Secret>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, Secret>,
        oauth: Option<OauthEdit>,
    },
}

#[derive(Debug, Clone)]
pub struct OauthEdit {
    pub client_id: String,
    pub client_secret: Option<Secret>,
    pub callback_port: Option<u16>,
    pub callback_path: Option<String>,
    pub callback_hostname: Option<String>,
}

/// A file as it was read, with the revision a write must still find.
pub struct McpFile {
    path: PathBuf,
    revision: FileRevision,
    /// What the file holds, which a write edits.
    on_disk: String,
    /// What every reader sees: the file in the latest format.
    current: String,
}

impl McpFile {
    pub fn load(path: &Path) -> Result<Self, McpFileError> {
        let bytes = atomic_file::read(path)?;
        let revision = atomic_file::revision_of(bytes.as_deref());
        let on_disk = bytes
            .map(String::from_utf8)
            .transpose()
            .map_err(|_| McpFileError::NotUnicode(path.to_path_buf()))?
            .unwrap_or_default();
        let current = migration::upgrade_text(on_disk.clone(), &MCP_FORMAT)?.text;
        Ok(Self {
            path: path.to_path_buf(),
            revision,
            on_disk,
            current,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn revision(&self) -> &FileRevision {
        &self.revision
    }

    /// Every server as the file writes it, its references unexpanded.
    pub fn servers(&self) -> Result<BTreeMap<String, RawServerConfig>, McpFileError> {
        let config: McpConfig =
            toml::from_str(&self.current).map_err(|error| McpFileError::Invalid {
                path: self.path.clone(),
                reason: error.message().to_owned(),
            })?;
        Ok(config.mcp.into_iter().collect())
    }

    /// Adds `name`, or replaces it with `edit`, while the file still holds
    /// `expected`. Whether it added it, and the revision it wrote.
    pub fn put(
        path: &Path,
        expected: &FileRevision,
        name: &str,
        edit: &ServerEdit,
    ) -> Result<(bool, FileRevision), McpFileError> {
        let mut added = false;
        let revision = Self::edit(path, expected, |servers| {
            added = !servers.contains_key(name);
            let server = servers
                .entry(name)
                .or_insert_with(|| Item::Table(Table::new()))
                .as_table_like_mut()
                .ok_or_else(|| invalid(path, name))?;
            apply(server, name, edit)
        })?;
        Ok((added, revision))
    }

    pub fn remove(
        path: &Path,
        expected: &FileRevision,
        name: &str,
    ) -> Result<FileRevision, McpFileError> {
        Self::edit(path, expected, |servers| {
            servers
                .remove(name)
                .map(drop)
                .ok_or_else(|| McpFileError::Unknown(name.to_owned()))
        })
    }

    pub fn set_enabled(
        path: &Path,
        expected: &FileRevision,
        name: &str,
        enabled: bool,
    ) -> Result<FileRevision, McpFileError> {
        Self::edit(path, expected, |servers| {
            let server = servers
                .get_mut(name)
                .ok_or_else(|| McpFileError::Unknown(name.to_owned()))?
                .as_table_like_mut()
                .ok_or_else(|| invalid(path, name))?;
            set_value(server, ENABLED_KEY, Value::from(enabled));
            Ok(())
        })
    }

    /// Runs `change` on the `[mcp]` table of the file at `path` while it holds
    /// `expected` in the latest format, and commits the result under the
    /// file's lock, which a concurrent writer must take too.
    fn edit(
        path: &Path,
        expected: &FileRevision,
        change: impl FnOnce(&mut dyn TableLike) -> Result<(), McpFileError>,
    ) -> Result<FileRevision, McpFileError> {
        let file = Self::load(path)?;
        if file.revision != *expected {
            return Err(McpFileError::Stale);
        }
        let mut document: DocumentMut =
            file.on_disk
                .parse()
                .map_err(|error: toml_edit::TomlError| McpFileError::Invalid {
                    path: path.to_path_buf(),
                    reason: error.message().to_owned(),
                })?;
        migration::ensure_current(&document, &MCP_FORMAT)?;
        if document.as_table().is_empty() {
            document.insert(
                CONFIG_VERSION_KEY,
                Item::Value(Value::from(i64::from(MCP_VERSION))),
            );
        }
        let servers = document
            .entry(SERVERS_KEY)
            .or_insert_with(|| {
                let mut table = Table::new();
                table.set_implicit(true);
                Item::Table(table)
            })
            .as_table_like_mut()
            .ok_or_else(|| McpFileError::Invalid {
                path: path.to_path_buf(),
                reason: format!("[{SERVERS_KEY}] is not a table"),
            })?;
        change(servers)?;
        atomic_file::commit(
            path,
            expected,
            document.to_string().as_bytes(),
            Locking::Required,
        )
        .map_err(|error| match error {
            AtomicFileError::Conflict { .. } => McpFileError::Stale,
            error => error.into(),
        })
    }
}

fn invalid(path: &Path, name: &str) -> McpFileError {
    McpFileError::Invalid {
        path: path.to_path_buf(),
        reason: format!("[{SERVERS_KEY}.{name}] is not a table"),
    }
}

fn apply(server: &mut dyn TableLike, name: &str, edit: &ServerEdit) -> Result<(), McpFileError> {
    if !edit.enabled || server.contains_key(ENABLED_KEY) {
        set_value(server, ENABLED_KEY, Value::from(edit.enabled));
    }
    match edit.timeout {
        Some(timeout) => set_value(
            server,
            TIMEOUT_KEY,
            Value::from(i64::try_from(timeout).unwrap_or(i64::MAX)),
        ),
        None => {
            server.remove(TIMEOUT_KEY);
        }
    }
    match &edit.transport {
        TransportEdit::Stdio {
            command,
            environment,
        } => {
            remove_keys(server, &HTTP_KEYS);
            let command: Array = command.iter().map(String::as_str).collect();
            set_value(server, COMMAND_KEY, Value::Array(command));
            merge_secrets(server, name, ENVIRONMENT_KEY, environment)
        }
        TransportEdit::Http {
            url,
            headers,
            oauth,
        } => {
            remove_keys(server, &STDIO_KEYS);
            set_value(server, URL_KEY, Value::from(url.as_str()));
            merge_secrets(server, name, HEADERS_KEY, headers)?;
            match oauth {
                Some(oauth) => apply_oauth(server, name, oauth),
                None => {
                    server.remove(OAUTH_KEY);
                    Ok(())
                }
            }
        }
    }
}

fn apply_oauth(
    server: &mut dyn TableLike,
    name: &str,
    oauth: &OauthEdit,
) -> Result<(), McpFileError> {
    let table = server
        .entry(OAUTH_KEY)
        .or_insert_with(|| Item::Value(Value::InlineTable(InlineTable::new())))
        .as_table_like_mut()
        .ok_or_else(|| McpFileError::Invalid {
            path: PathBuf::new(),
            reason: format!("{SERVERS_KEY}.{name}.{OAUTH_KEY} is not a table"),
        })?;
    set_value(table, CLIENT_ID_KEY, Value::from(oauth.client_id.as_str()));
    match &oauth.client_secret {
        None => {
            table.remove(CLIENT_SECRET_KEY);
        }
        Some(secret) => set_secret(table, name, OAUTH_KEY, CLIENT_SECRET_KEY, secret)?,
    }
    let optional: [(&str, Option<Value>); 3] = [
        (
            CALLBACK_PORT_KEY,
            oauth.callback_port.map(|port| Value::from(i64::from(port))),
        ),
        (
            CALLBACK_PATH_KEY,
            oauth.callback_path.as_deref().map(Value::from),
        ),
        (
            CALLBACK_HOSTNAME_KEY,
            oauth.callback_hostname.as_deref().map(Value::from),
        ),
    ];
    for (key, value) in optional {
        match value {
            Some(value) => set_value(table, key, value),
            None => {
                table.remove(key);
            }
        }
    }
    Ok(())
}

fn remove_keys(server: &mut dyn TableLike, keys: &[&str]) {
    for key in keys {
        server.remove(key);
    }
}

/// Makes the table at `field` hold exactly `entries`: a kept one stays as
/// written, comments and references included, and one not named goes.
fn merge_secrets(
    server: &mut dyn TableLike,
    name: &str,
    field: &'static str,
    entries: &BTreeMap<String, Secret>,
) -> Result<(), McpFileError> {
    if entries.is_empty() {
        server.remove(field);
        return Ok(());
    }
    let table = server
        .entry(field)
        .or_insert_with(|| Item::Value(Value::InlineTable(InlineTable::new())))
        .as_table_like_mut()
        .ok_or_else(|| McpFileError::Invalid {
            path: PathBuf::new(),
            reason: format!("{SERVERS_KEY}.{name}.{field} is not a table"),
        })?;
    let dropped: Vec<String> = table
        .iter()
        .map(|(key, _)| key.to_owned())
        .filter(|key| !entries.contains_key(key))
        .collect();
    for key in dropped {
        table.remove(&key);
    }
    for (key, secret) in entries {
        set_secret(table, name, field, key, secret)?;
    }
    Ok(())
}

fn set_secret(
    table: &mut dyn TableLike,
    server: &str,
    field: &'static str,
    key: &str,
    secret: &Secret,
) -> Result<(), McpFileError> {
    match secret {
        Secret::Keep if table.contains_key(key) => Ok(()),
        Secret::Keep => Err(McpFileError::NothingToKeep {
            server: server.to_owned(),
            field,
            name: key.to_owned(),
        }),
        Secret::Set(value) => {
            set_value(table, key, Value::from(value.as_str()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_config::mcp::MCP_FILE;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{McpFile, McpFileError, OauthEdit, Secret, ServerEdit, TransportEdit};
    use crate::mcp::config::RawTransport;

    const SERVER: &str = "docs";
    const OTHER: &str = "other";
    const URL: &str = "https://mcp.example.com/mcp";
    const AUTHORIZATION: &str = "Authorization";
    const REFERENCE: &str = "Bearer {env:DOCS_TOKEN}";
    const COMMENT: &str = "# keep this comment";
    const NEW_SECRET: &str = "s3cret-new";

    fn file(contents: &str) -> (TempDir, std::path::PathBuf) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(MCP_FILE);
        fs::write(&path, contents).unwrap();
        (directory, path)
    }

    fn http(headers: &[(&str, Secret)]) -> ServerEdit {
        ServerEdit {
            enabled: true,
            timeout: None,
            transport: TransportEdit::Http {
                url: URL.to_owned(),
                headers: headers
                    .iter()
                    .map(|(name, secret)| ((*name).to_owned(), secret.clone()))
                    .collect(),
                oauth: None,
            },
        }
    }

    fn written() -> String {
        format!(
            "version = 2\n{COMMENT}\n[mcp.{SERVER}]\nurl = \"{URL}\"\nheaders = {{ {AUTHORIZATION} = \"{REFERENCE}\", X-Old = \"old\" }}\n\n[mcp.{OTHER}]\ncommand = [\"run\"]\n"
        )
    }

    #[test]
    fn the_servers_read_as_written() {
        let (_directory, path) = file(&written());

        let servers = McpFile::load(&path).unwrap().servers().unwrap();

        let RawTransport::Http(http) = &servers[SERVER].transport else {
            panic!("{SERVER} reads as stdio");
        };
        assert_eq!(http.headers[AUTHORIZATION], REFERENCE);
        assert!(matches!(servers[OTHER].transport, RawTransport::Stdio(_)));
    }

    #[test]
    fn an_edit_keeps_comments_references_and_other_servers() {
        let (_directory, path) = file(&written());
        let loaded = McpFile::load(&path).unwrap();

        let (added, _) = McpFile::put(
            &path,
            loaded.revision(),
            SERVER,
            &http(&[(AUTHORIZATION, Secret::Keep)]),
        )
        .unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(!added);
        assert!(text.contains(COMMENT), "{text}");
        assert!(text.contains(REFERENCE), "{text}");
        assert!(!text.contains("X-Old"), "{text}");
        assert!(text.contains(&format!("[mcp.{OTHER}]")), "{text}");
    }

    #[test]
    fn a_new_server_in_a_new_file_declares_the_version() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(MCP_FILE);
        let loaded = McpFile::load(&path).unwrap();
        let mut edit = http(&[(AUTHORIZATION, Secret::Set(NEW_SECRET.to_owned()))]);
        if let TransportEdit::Http { oauth, .. } = &mut edit.transport {
            *oauth = Some(OauthEdit {
                client_id: "client".to_owned(),
                client_secret: None,
                callback_port: Some(19876),
                callback_path: None,
                callback_hostname: None,
            });
        }

        let (added, _) = McpFile::put(&path, loaded.revision(), SERVER, &edit).unwrap();

        let reread = McpFile::load(&path).unwrap();
        assert!(added);
        assert!(
            reread.on_disk.starts_with("version = 2"),
            "{}",
            reread.on_disk
        );
        let RawTransport::Http(http) = &reread.servers().unwrap()[SERVER].transport else {
            panic!("{SERVER} reads as stdio");
        };
        assert_eq!(http.headers[AUTHORIZATION], NEW_SECRET);
        assert_eq!(http.oauth.as_ref().unwrap().callback_port, Some(19876));
    }

    #[test]
    fn keeping_a_value_the_server_lacks_is_refused() {
        let (_directory, path) = file(&written());
        let loaded = McpFile::load(&path).unwrap();

        let refused = McpFile::put(
            &path,
            loaded.revision(),
            SERVER,
            &http(&[("X-Missing", Secret::Keep)]),
        );

        assert!(matches!(refused, Err(McpFileError::NothingToKeep { .. })));
        assert_eq!(fs::read_to_string(&path).unwrap(), written());
    }

    #[test_case(true ; "remove")]
    #[test_case(false ; "toggle")]
    fn a_write_at_an_old_revision_is_stale(remove: bool) {
        let (_directory, path) = file(&written());
        let loaded = McpFile::load(&path).unwrap();
        fs::write(&path, format!("{}\n# edited\n", written())).unwrap();

        let refused = if remove {
            McpFile::remove(&path, loaded.revision(), SERVER)
        } else {
            McpFile::set_enabled(&path, loaded.revision(), SERVER, false)
        };

        assert!(matches!(refused, Err(McpFileError::Stale)));
    }

    #[test]
    fn a_file_waiting_for_its_upgrade_is_never_written() {
        let contents = format!("[mcp.{OTHER}]\ncommand = [\"run\"]\n");
        let (_directory, path) = file(&contents);
        let loaded = McpFile::load(&path).unwrap();

        let refused = McpFile::set_enabled(&path, loaded.revision(), OTHER, false);

        assert!(matches!(
            refused,
            Err(McpFileError::Format(
                caudra_config::migration::MigrationError::Pending { .. }
            ))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
    }
}
