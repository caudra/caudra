use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::id::SignInId;
use crate::{
    StateDir, StorageError, atomic_write_permissions, exclusive_state_lock,
    exclusive_state_lock_within,
};

pub(crate) const AUTH_DIR: &str = "auth";
pub(crate) const AUTH_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const PRIVATE_MODE_MASK: u32 = 0o077;
const REFRESH_BUFFER_SECS: u64 = 60;
const ACCESS_FIELD: &str = "access";
const API_KEY_FIELD: &str = "api_key";
const EXPIRES_FIELD: &str = "expires";
const REFRESH_FIELD: &str = "refresh";
const REDACTED: &str = "<redacted>";
const WORKCELL_AUTH_DIR: &str = "workcell";
const JSON_EXTENSION: &str = "json";
const LOCK_EXTENSION: &str = "lock";
const DECISION_AUTH_DIR: &str = "decisions";
const EMBEDDING_AUTH_DIR: &str = "embeddings";
const IMAGE_AUTH_DIR: &str = "images";
const WORKCELL_CREDENTIAL_VERSION: u32 = 1;
const WORKCELL_CREDENTIAL_FILE_MAX_BYTES: usize = MAX_WORKCELL_BEARER_TOKEN_BYTES + 1024;

pub const MAX_WORKCELL_CREDENTIAL_NAME_BYTES: usize = 64;
pub const MAX_WORKCELL_BEARER_TOKEN_BYTES: usize = 16 * 1024;
pub const MAX_NAME_BYTES: usize = 64;
pub const MAX_MCP_SERVER_NAME_BYTES: usize = 64;
/// Long enough for another process to finish one MCP token renewal.
pub const MCP_AUTH_LOCK_WAIT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "an MCP server name is 1 to {MAX_MCP_SERVER_NAME_BYTES} ASCII letters, digits, and hyphens"
)]
pub struct InvalidMcpServerName;

/// An MCP server's name as `mcp.toml` takes it. It keys the server's token
/// and lock files, so it only ever names a file in the auth directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct McpServerName(String);

impl McpServerName {
    pub fn new(name: &str) -> Result<Self, InvalidMcpServerName> {
        if is_valid_mcp_server_name(name) {
            Ok(Self(name.to_owned()))
        } else {
            Err(InvalidMcpServerName)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for McpServerName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

pub fn is_valid_mcp_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_MCP_SERVER_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("name must not be empty")]
    Empty,
    #[error("name exceeds {MAX_NAME_BYTES} bytes")]
    TooLong,
    #[error("name must start with a lowercase ASCII letter or digit")]
    InvalidStart,
    #[error("name may contain only lowercase ASCII letters, digits, '-', and '_'")]
    InvalidCharacter,
}

/// Decision endpoint and account names key both a `providers.toml` entry and
/// a credential file, so they stay safe as a file stem and a bare TOML key.
pub fn validate_name(name: &str) -> Result<(), NameError> {
    let first = name.bytes().next().ok_or(NameError::Empty)?;
    if name.len() > MAX_NAME_BYTES {
        return Err(NameError::TooLong);
    }
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(NameError::InvalidStart);
    }
    if !name.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
    }) {
        return Err(NameError::InvalidCharacter);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WorkcellCredentialNameError {
    #[error("Workcell credential name must not be empty")]
    Empty,
    #[error("Workcell credential name exceeds {MAX_WORKCELL_CREDENTIAL_NAME_BYTES} bytes")]
    TooLong,
    #[error("Workcell credential name must start with an ASCII letter or digit")]
    InvalidStart,
    #[error("Workcell credential name may contain only ASCII letters, digits, '.', '-', and '_'")]
    InvalidCharacter,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WorkcellCredentialName(String);

impl WorkcellCredentialName {
    pub fn new(name: impl Into<String>) -> Result<Self, WorkcellCredentialNameError> {
        let name = name.into();
        if name.is_empty() {
            return Err(WorkcellCredentialNameError::Empty);
        }
        if name.len() > MAX_WORKCELL_CREDENTIAL_NAME_BYTES {
            return Err(WorkcellCredentialNameError::TooLong);
        }
        if !name.as_bytes()[0].is_ascii_alphanumeric() {
            return Err(WorkcellCredentialNameError::InvalidStart);
        }
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return Err(WorkcellCredentialNameError::InvalidCharacter);
        }
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for WorkcellCredentialName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("WorkcellCredentialName")
            .field(&self.0)
            .finish()
    }
}

impl fmt::Display for WorkcellCredentialName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for WorkcellCredentialName {
    type Err = WorkcellCredentialNameError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::new(name)
    }
}

impl TryFrom<String> for WorkcellCredentialName {
    type Error = WorkcellCredentialNameError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(name)
    }
}

impl From<WorkcellCredentialName> for String {
    fn from(name: WorkcellCredentialName) -> Self {
        name.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WorkcellCredentialRefError {
    #[error("Workcell credential reference must use credential:NAME")]
    InvalidPrefix,
    #[error(transparent)]
    InvalidName(#[from] WorkcellCredentialNameError),
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WorkcellCredentialRef(WorkcellCredentialName);

impl WorkcellCredentialRef {
    pub fn new(name: WorkcellCredentialName) -> Self {
        Self(name)
    }

    pub fn name(&self) -> &WorkcellCredentialName {
        &self.0
    }
}

impl fmt::Debug for WorkcellCredentialRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("WorkcellCredentialRef")
            .field(&format_args!("credential:{}", self.0))
            .finish()
    }
}

impl fmt::Display for WorkcellCredentialRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "credential:{}", self.0)
    }
}

impl FromStr for WorkcellCredentialRef {
    type Err = WorkcellCredentialRefError;

    fn from_str(reference: &str) -> Result<Self, Self::Err> {
        let name = reference
            .strip_prefix("credential:")
            .ok_or(WorkcellCredentialRefError::InvalidPrefix)?;
        Ok(Self(WorkcellCredentialName::new(name)?))
    }
}

impl TryFrom<String> for WorkcellCredentialRef {
    type Error = WorkcellCredentialRefError;

    fn try_from(reference: String) -> Result<Self, Self::Error> {
        Self::from_str(&reference)
    }
}

impl From<WorkcellCredentialRef> for String {
    fn from(reference: WorkcellCredentialRef) -> Self {
        reference.to_string()
    }
}

#[derive(PartialEq, Eq)]
pub struct WorkcellCredential {
    bearer_token: String,
}

impl WorkcellCredential {
    pub fn new(bearer_token: String) -> Result<Self, StorageError> {
        if bearer_token.is_empty() {
            return Err(StorageError::InvalidWorkcellCredential(
                "bearer token must not be empty".into(),
            ));
        }
        if bearer_token.len() > MAX_WORKCELL_BEARER_TOKEN_BYTES {
            return Err(StorageError::InvalidWorkcellCredential(format!(
                "bearer token exceeds {MAX_WORKCELL_BEARER_TOKEN_BYTES} bytes"
            )));
        }
        if bearer_token.chars().any(char::is_whitespace) {
            return Err(StorageError::InvalidWorkcellCredential(
                "bearer token must not contain whitespace".into(),
            ));
        }
        Ok(Self { bearer_token })
    }

    pub fn bearer_token(&self) -> &str {
        &self.bearer_token
    }
}

impl fmt::Debug for WorkcellCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkcellCredential")
            .field("bearer_token", &REDACTED)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkcellCredentialMetadata {
    pub name: WorkcellCredentialName,
    pub updated_at_millis: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkcellCredentialRecord {
    version: u32,
    bearer_token: String,
}

#[derive(Serialize)]
struct WorkcellCredentialRecordRef<'a> {
    version: u32,
    bearer_token: &'a str,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access: String,
    pub refresh: String,
    pub expires: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

impl fmt::Debug for OAuthTokens {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OAuthTokens")
            .field(ACCESS_FIELD, &REDACTED)
            .field(REFRESH_FIELD, &REDACTED)
            .field(EXPIRES_FIELD, &self.expires)
            .field("account_id", &self.account_id.as_ref().map(|_| REDACTED))
            .finish()
    }
}

impl OAuthTokens {
    pub fn is_expired(&self) -> bool {
        now_millis() + REFRESH_BUFFER_SECS * 1000 >= self.expires
    }

    pub fn is_hard_expired(&self) -> bool {
        now_millis() >= self.expires
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct McpAuthData {
    pub server_url: String,
    pub tokens: Option<OAuthTokens>,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub client_secret_expires_at: Option<u64>,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    /// Token endpoint pinned at interactive auth. Silent refresh reuses it
    /// instead of trusting fresh discovery, so a later-compromised server
    /// cannot redirect the refresh token and client secret elsewhere.
    #[serde(default)]
    pub token_endpoint: Option<String>,
    /// Authorization server that issued `client_id`. A stored client is only
    /// reused with the same issuer, since client IDs are unique per server.
    #[serde(default)]
    pub issuer: Option<String>,
    /// Names the interactive sign-in `tokens` came from and stays through
    /// each renewal, so a holder tells a new sign-in from a renewed one. It
    /// holds no secret. `None` for tokens stored before Caudra named them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
}

impl McpAuthData {
    /// A name for a new interactive sign-in, unlike any other.
    pub fn new_sign_in() -> String {
        SignInId::generate().to_string()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCredentials {
    pub api_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// How Caudra came by the key, `None` for one pasted, imported, or
    /// saved before Caudra recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<KeyOrigin>,
}

/// How Caudra came by a stored key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "snake_case")]
pub enum KeyOrigin {
    /// Caudra's own device sign-in, which the provider granted `scope`, as
    /// it named the scopes.
    DeviceSignIn { scope: String },
}

impl fmt::Debug for ProviderCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderCredentials")
            .field(API_KEY_FIELD, &REDACTED)
            .field("host", &self.host)
            .field("origin", &self.origin)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderAuth {
    OAuth(OAuthTokens),
    ApiKey(ProviderCredentials),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderAuthKind {
    OAuth,
    ApiKey,
}

impl ProviderCredentials {
    pub fn masked_api_key(&self) -> String {
        if self.api_key.len() > 8 {
            format!(
                "{}...{}",
                &self.api_key[..4],
                &self.api_key[self.api_key.len() - 4..]
            )
        } else {
            "****".to_string()
        }
    }
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn workcell_auth_path(dir: &StateDir, name: &WorkcellCredentialName) -> PathBuf {
    dir.persistent_path()
        .join(AUTH_DIR)
        .join(WORKCELL_AUTH_DIR)
        .join(format!("{name}.json"))
}

fn workcell_auth_lock_path(dir: &StateDir, name: &WorkcellCredentialName) -> PathBuf {
    dir.persistent_path()
        .join(AUTH_DIR)
        .join(WORKCELL_AUTH_DIR)
        .join(format!("{name}.lock"))
}

fn named_auth_path(
    dir: &StateDir,
    kind: &str,
    name: &str,
    extension: &str,
) -> Result<PathBuf, StorageError> {
    validate_name(name)?;
    Ok(dir
        .persistent_path()
        .join(AUTH_DIR)
        .join(kind)
        .join(format!("{name}.{extension}")))
}

fn load_named_credentials(
    dir: &StateDir,
    kind: &str,
    name: &str,
) -> Result<Option<ProviderCredentials>, StorageError> {
    try_load_auth(&named_auth_path(dir, kind, name, "json")?)
}

fn save_named_credentials(
    dir: &StateDir,
    kind: &str,
    name: &str,
    api_key: &str,
) -> Result<(), StorageError> {
    let _lock = exclusive_state_lock(&named_auth_path(dir, kind, name, "lock")?, AUTH_FILE_MODE)?;
    let credentials = ProviderCredentials {
        api_key: api_key.to_owned(),
        host: None,
        origin: None,
    };
    save_auth(&named_auth_path(dir, kind, name, "json")?, &credentials)
}

fn delete_named_credentials(dir: &StateDir, kind: &str, name: &str) -> Result<bool, StorageError> {
    let _lock = exclusive_state_lock(&named_auth_path(dir, kind, name, "lock")?, AUTH_FILE_MODE)?;
    delete_auth(&named_auth_path(dir, kind, name, "json")?)
}

fn load_auth<T: DeserializeOwned>(path: &Path) -> Option<T> {
    try_load_auth(path).ok().flatten()
}

fn try_load_auth<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StorageError> {
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(Some(serde_json::from_str(&data)?))
}

pub(crate) fn try_load_provider_auth_path(
    path: &Path,
) -> Result<Option<ProviderAuth>, StorageError> {
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = serde_json::from_str(&data)?;
    let object = value
        .as_object()
        .ok_or_else(|| StorageError::InvalidProviderAuth("expected a JSON object".into()))?;
    let has_api_key = object.contains_key(API_KEY_FIELD);
    let has_oauth = [ACCESS_FIELD, REFRESH_FIELD, EXPIRES_FIELD]
        .iter()
        .any(|field| object.contains_key(*field));
    match (has_api_key, has_oauth) {
        (true, false) => serde_json::from_value(value)
            .map(ProviderAuth::ApiKey)
            .map(Some)
            .map_err(Into::into),
        (false, true) => serde_json::from_value(value)
            .map(ProviderAuth::OAuth)
            .map(Some)
            .map_err(Into::into),
        (true, true) => Err(StorageError::InvalidProviderAuth(
            "contains both OAuth and API-key fields".into(),
        )),
        (false, false) => Err(StorageError::InvalidProviderAuth(
            "missing OAuth or API-key fields".into(),
        )),
    }
}

pub(crate) fn save_auth(path: &Path, data: &impl Serialize) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(data)?;
    atomic_write_permissions(path, json.as_bytes(), AUTH_FILE_MODE)?;
    debug!(path = %path.display(), "auth data saved");
    Ok(())
}

pub(crate) fn delete_auth(path: &Path) -> Result<bool, StorageError> {
    if path.exists() {
        fs::remove_file(path)?;
        return Ok(true);
    }
    Ok(false)
}

pub fn load_workcell_credential(
    dir: &StateDir,
    name: &WorkcellCredentialName,
) -> Result<Option<WorkcellCredential>, StorageError> {
    let Some(data) = read_private_credential(
        &workcell_auth_path(dir, name),
        WORKCELL_CREDENTIAL_FILE_MAX_BYTES,
        StorageError::InvalidWorkcellCredential,
    )?
    else {
        return Ok(None);
    };
    let record: WorkcellCredentialRecord = serde_json::from_str(&data)?;
    if record.version != WORKCELL_CREDENTIAL_VERSION {
        return Err(StorageError::InvalidWorkcellCredential(format!(
            "unsupported credential record version {}",
            record.version
        )));
    }
    WorkcellCredential::new(record.bearer_token).map(Some)
}

/// Reads a secret only the current user can reach: never through a symlink,
/// only from a regular file, owner-only on Unix, and at most `max_bytes`.
/// `invalid` names the refusal in the caller's own error.
pub(crate) fn read_private_credential(
    path: &Path,
    max_bytes: usize,
    invalid: fn(String) -> StorageError,
) -> Result<Option<String>, StorageError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(invalid(format!(
                "{} must be a regular file, not a symlink",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid(format!(
            "{} must be a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    if metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.permissions().mode() & PRIVATE_MODE_MASK != 0
    {
        return Err(invalid(format!(
            "{0} must be owner-only and owned by the current user; try: chmod 600 {0}",
            path.display()
        )));
    }
    let mut data = String::new();
    file.take(max_bytes as u64 + 1).read_to_string(&mut data)?;
    if data.len() > max_bytes {
        return Err(invalid(format!(
            "{} exceeds the {max_bytes}-byte limit",
            path.display()
        )));
    }
    Ok(Some(data))
}

pub fn save_workcell_credential(
    dir: &StateDir,
    name: &WorkcellCredentialName,
    credential: &WorkcellCredential,
) -> Result<(), StorageError> {
    let _lock = exclusive_state_lock(&workcell_auth_lock_path(dir, name), AUTH_FILE_MODE)?;
    let record = WorkcellCredentialRecordRef {
        version: WORKCELL_CREDENTIAL_VERSION,
        bearer_token: credential.bearer_token(),
    };
    save_auth(&workcell_auth_path(dir, name), &record)
}

pub fn list_workcell_credentials(
    dir: &StateDir,
) -> Result<Vec<WorkcellCredentialMetadata>, StorageError> {
    let directory = dir.persistent_path().join(AUTH_DIR).join(WORKCELL_AUTH_DIR);
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut credentials = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(name) = WorkcellCredentialName::new(stem) else {
            continue;
        };
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        let updated_at_millis = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_millis() as u64);
        credentials.push(WorkcellCredentialMetadata {
            name,
            updated_at_millis,
        });
    }
    credentials.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(credentials)
}

pub fn delete_workcell_credential(
    dir: &StateDir,
    name: &WorkcellCredentialName,
) -> Result<bool, StorageError> {
    let _lock = exclusive_state_lock(&workcell_auth_lock_path(dir, name), AUTH_FILE_MODE)?;
    delete_auth(&workcell_auth_path(dir, name))
}

fn mcp_auth_path(dir: &StateDir, server_name: &McpServerName, extension: &str) -> PathBuf {
    dir.persistent_path()
        .join(AUTH_DIR)
        .join(format!("mcp-{server_name}.{extension}"))
}

pub fn load_mcp_auth(
    dir: &StateDir,
    server_name: &McpServerName,
    expected_url: &str,
) -> Option<McpAuthData> {
    let data: McpAuthData = load_auth(&mcp_auth_path(dir, server_name, JSON_EXTENSION))?;
    if data.server_url != expected_url {
        return None;
    }
    if let Some(expires_at) = data.client_secret_expires_at
        && now_millis() / 1000 >= expires_at
    {
        return None;
    }
    Some(data)
}

pub fn save_mcp_auth(
    dir: &StateDir,
    server_name: &McpServerName,
    data: &McpAuthData,
) -> Result<(), StorageError> {
    save_auth(&mcp_auth_path(dir, server_name, JSON_EXTENSION), data)
}

/// Deletes `server_name`'s MCP tokens under its lock, so a renewal in flight
/// finishes first and cannot store them again.
pub fn delete_mcp_auth(dir: &StateDir, server_name: &McpServerName) -> Result<bool, StorageError> {
    let _lock = hold_mcp_auth(dir, server_name)?;
    delete_auth(&mcp_auth_path(dir, server_name, JSON_EXTENSION))
}

/// [`lock_mcp_auth`] for up to [`MCP_AUTH_LOCK_WAIT`], or
/// [`StorageError::McpAuthBusy`] while another holder still has it.
pub fn hold_mcp_auth(dir: &StateDir, server_name: &McpServerName) -> Result<File, StorageError> {
    lock_mcp_auth(dir, server_name, MCP_AUTH_LOCK_WAIT)?.ok_or(StorageError::McpAuthBusy)
}

/// Holds every change of `server_name`'s MCP tokens, in this process and any
/// other on the same state directory, until dropped, so a rotating refresh
/// token is spent once. Waits up to `wait`, then answers `None` while another
/// holder still has it.
pub fn lock_mcp_auth(
    dir: &StateDir,
    server_name: &McpServerName,
    wait: Duration,
) -> Result<Option<File>, StorageError> {
    exclusive_state_lock_within(
        &mcp_auth_path(dir, server_name, LOCK_EXTENSION),
        AUTH_FILE_MODE,
        wait,
    )
}

pub fn load_decision_credentials(
    dir: &StateDir,
    name: &str,
) -> Result<Option<ProviderCredentials>, StorageError> {
    load_named_credentials(dir, DECISION_AUTH_DIR, name)
}

pub fn save_decision_credentials(
    dir: &StateDir,
    name: &str,
    api_key: &str,
) -> Result<(), StorageError> {
    save_named_credentials(dir, DECISION_AUTH_DIR, name, api_key)
}

pub fn delete_decision_credentials(dir: &StateDir, name: &str) -> Result<bool, StorageError> {
    delete_named_credentials(dir, DECISION_AUTH_DIR, name)
}

pub fn load_embedding_credentials(
    dir: &StateDir,
    name: &str,
) -> Result<Option<ProviderCredentials>, StorageError> {
    load_named_credentials(dir, EMBEDDING_AUTH_DIR, name)
}

pub fn save_embedding_credentials(
    dir: &StateDir,
    name: &str,
    api_key: &str,
) -> Result<(), StorageError> {
    save_named_credentials(dir, EMBEDDING_AUTH_DIR, name, api_key)
}

pub fn delete_embedding_credentials(dir: &StateDir, name: &str) -> Result<bool, StorageError> {
    delete_named_credentials(dir, EMBEDDING_AUTH_DIR, name)
}

/// The key saved for an image backend, such as `bfl` or a custom
/// `[images.<name>]` endpoint.
pub fn load_image_credentials(
    dir: &StateDir,
    name: &str,
) -> Result<Option<ProviderCredentials>, StorageError> {
    load_named_credentials(dir, IMAGE_AUTH_DIR, name)
}

pub fn save_image_credentials(
    dir: &StateDir,
    name: &str,
    api_key: &str,
) -> Result<(), StorageError> {
    save_named_credentials(dir, IMAGE_AUTH_DIR, name, api_key)
}

pub fn delete_image_credentials(dir: &StateDir, name: &str) -> Result<bool, StorageError> {
    delete_named_credentials(dir, IMAGE_AUTH_DIR, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;
    use test_case::test_case;

    const TEST_PROVIDER: &str = "anthropic";
    const TEST_URL: &str = "https://mcp.example.com";

    fn test_tokens() -> OAuthTokens {
        OAuthTokens {
            access: "access_tok".into(),
            refresh: "refresh_tok".into(),
            expires: 9_999_999_999,
            account_id: None,
        }
    }

    fn test_mcp_data() -> McpAuthData {
        McpAuthData {
            server_url: TEST_URL.into(),
            tokens: None,
            client_id: "client-123".into(),
            client_secret: None,
            client_secret_expires_at: None,
            redirect_uri: None,
            token_endpoint: None,
            issuer: None,
            sign_in: None,
        }
    }

    fn auth_path(dir: &StateDir, filename: &str) -> PathBuf {
        dir.persistent_path()
            .join(AUTH_DIR)
            .join(format!("{filename}.{JSON_EXTENSION}"))
    }

    fn server(name: &str) -> McpServerName {
        McpServerName::new(name).unwrap()
    }

    /// A name only ever keys a file of its own in the auth directory.
    #[test_case("" ; "empty")]
    #[test_case(".." ; "parent")]
    #[test_case("a/b" ; "slash")]
    #[test_case("a\\b" ; "backslash")]
    #[test_case("a\0b" ; "nul")]
    #[test_case("a.b" ; "dot")]
    fn mcp_server_names_hold_no_path(name: &str) {
        assert_eq!(McpServerName::new(name), Err(InvalidMcpServerName));
    }

    #[test]
    fn mcp_server_names_are_bounded() {
        assert!(McpServerName::new(&"x".repeat(MAX_MCP_SERVER_NAME_BYTES)).is_ok());
        assert!(McpServerName::new(&"x".repeat(MAX_MCP_SERVER_NAME_BYTES + 1)).is_err());
    }

    #[test_case(0,                              true  ; "epoch_is_expired")]
    #[test_case(now_millis() + 3_600_000,       false ; "future_is_valid")]
    fn token_expiry(expires: u64, expected: bool) {
        let tokens = OAuthTokens {
            access: "a".into(),
            refresh: "r".into(),
            expires,
            account_id: None,
        };
        assert_eq!(tokens.is_expired(), expected);
    }

    fn legacy_auth(dir: &StateDir, provider: &str) -> Result<Option<ProviderAuth>, StorageError> {
        try_load_provider_auth_path(&auth_path(dir, provider))
    }

    #[test]
    fn provider_auth_classifies_existing_file_shapes() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let tokens = test_tokens();
        save_auth(&auth_path(&dir, TEST_PROVIDER), &tokens).unwrap();
        assert_eq!(
            legacy_auth(&dir, TEST_PROVIDER).unwrap(),
            Some(ProviderAuth::OAuth(tokens))
        );

        let credentials = ProviderCredentials {
            api_key: "api-key".into(),
            host: None,
            origin: None,
        };
        save_auth(&auth_path(&dir, TEST_PROVIDER), &credentials).unwrap();
        assert_eq!(
            legacy_auth(&dir, TEST_PROVIDER).unwrap(),
            Some(ProviderAuth::ApiKey(credentials))
        );
    }

    #[test_case(r#"{"api_key":"key"}"#, None ; "saved_before_origins")]
    #[test_case(
        r#"{"api_key":"key","origin":{"via":"device_sign_in","scope":"read:user"}}"#,
        Some(KeyOrigin::DeviceSignIn { scope: "read:user".into() })
        ; "device_sign_in"
    )]
    fn a_key_keeps_how_caudra_came_by_it(saved: &str, expected: Option<KeyOrigin>) {
        let credentials: ProviderCredentials = serde_json::from_str(saved).unwrap();

        assert_eq!(credentials.origin, expected);
        assert_eq!(serde_json::to_string(&credentials).unwrap(), saved);
    }

    #[test]
    fn provider_auth_rejects_ambiguous_files() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let path = auth_path(&dir, TEST_PROVIDER);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            r#"{"api_key":"key","access":"a","refresh":"r","expires":1}"#,
        )
        .unwrap();

        assert!(matches!(
            legacy_auth(&dir, TEST_PROVIDER),
            Err(StorageError::InvalidProviderAuth(_))
        ));
    }

    #[test]
    fn ephemeral_access_uses_the_persistent_root() {
        let tmp = TempDir::new().unwrap();
        let persistent = tmp.path().join("persistent");
        let volatile = tmp.path().join("volatile");
        let dir = StateDir::split(volatile.clone(), persistent.clone());

        save_auth(&auth_path(&dir, TEST_PROVIDER), &test_tokens()).unwrap();

        assert!(legacy_auth(&dir, TEST_PROVIDER).unwrap().is_some());
        assert!(
            persistent
                .join(AUTH_DIR)
                .join(format!("{TEST_PROVIDER}.json"))
                .is_file()
        );
        assert!(!volatile.join(AUTH_DIR).exists());
    }

    #[test]
    fn workcell_credential_crud_is_purpose_specific_and_owner_only() {
        const NAME: &str = "production";
        const TOKEN: &str = "bearer-private-value";
        const SESSION_DATABASE: &str = "caudra.db";

        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let name = WorkcellCredentialName::new(NAME).unwrap();
        let credential = WorkcellCredential::new(TOKEN.to_owned()).unwrap();

        save_workcell_credential(&dir, &name, &credential).unwrap();

        let loaded = load_workcell_credential(&dir, &name).unwrap().unwrap();
        assert_eq!(loaded.bearer_token(), TOKEN);
        let listed = list_workcell_credentials(&dir).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, name);
        let metadata_json = serde_json::to_string(&listed).unwrap();
        assert!(!metadata_json.contains(TOKEN));
        assert!(!dir.path().join(SESSION_DATABASE).exists());
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(workcell_auth_path(&dir, &name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            AUTH_FILE_MODE
        );

        assert!(delete_workcell_credential(&dir, &name).unwrap());
        assert!(load_workcell_credential(&dir, &name).unwrap().is_none());
        assert!(!delete_workcell_credential(&dir, &name).unwrap());
    }

    #[test]
    fn workcell_credential_debug_and_metadata_redact_bearer() {
        const TOKEN: &str = "bearer-private-value";

        let credential = WorkcellCredential::new(TOKEN.to_owned()).unwrap();
        let debug = format!("{credential:?}");

        assert!(!debug.contains(TOKEN));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn credentials_never_print_their_secrets() {
        const ACCESS: &str = "access-canary";
        const REFRESH: &str = "refresh-canary";
        const ACCOUNT: &str = "account-canary";
        const KEY: &str = "key-canary";
        let tokens = OAuthTokens {
            access: ACCESS.into(),
            refresh: REFRESH.into(),
            expires: 0,
            account_id: Some(ACCOUNT.into()),
        };
        let key = ProviderCredentials {
            api_key: KEY.into(),
            host: None,
            origin: None,
        };

        let printed = format!(
            "{tokens:?} {key:?} {:?}",
            ProviderAuth::OAuth(tokens.clone())
        );

        for secret in [ACCESS, REFRESH, ACCOUNT, KEY] {
            assert!(!printed.contains(secret), "{printed}");
        }
    }

    #[test]
    fn workcell_credential_names_refs_and_tokens_are_bounded() {
        assert_eq!(
            WorkcellCredentialName::new("x".repeat(MAX_WORKCELL_CREDENTIAL_NAME_BYTES + 1)),
            Err(WorkcellCredentialNameError::TooLong)
        );
        assert!(matches!(
            WorkcellCredentialRef::from_str("env:WORKCELL_TOKEN"),
            Err(WorkcellCredentialRefError::InvalidPrefix)
        ));
        let reference = WorkcellCredentialRef::from_str("credential:production").unwrap();
        let serialized = serde_json::to_string(&reference).unwrap();
        assert_eq!(serialized, r#""credential:production""#);
        assert!(matches!(
            WorkcellCredential::new("x".repeat(MAX_WORKCELL_BEARER_TOKEN_BYTES + 1)),
            Err(StorageError::InvalidWorkcellCredential(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn workcell_credential_loader_rejects_symlinks_and_exposed_files() {
        use std::os::unix::fs::symlink;

        const NAME: &str = "production";
        const TOKEN: &str = "bearer-private-value";

        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let name = WorkcellCredentialName::new(NAME).unwrap();
        let credential = WorkcellCredential::new(TOKEN.to_owned()).unwrap();
        save_workcell_credential(&dir, &name, &credential).unwrap();
        let path = workcell_auth_path(&dir, &name);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(matches!(
            load_workcell_credential(&dir, &name),
            Err(StorageError::InvalidWorkcellCredential(_))
        ));

        fs::remove_file(&path).unwrap();
        let target = tmp.path().join("credential-target.json");
        fs::write(
            &target,
            format!(r#"{{"version":1,"bearer_token":"{TOKEN}"}}"#),
        )
        .unwrap();
        symlink(target, path).unwrap();
        assert!(matches!(
            load_workcell_credential(&dir, &name),
            Err(StorageError::InvalidWorkcellCredential(_))
        ));
    }

    #[test]
    fn decision_credentials_round_trip_owner_only() {
        const NAME: &str = "openai";
        const KEY: &str = "sk-decision-test";

        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        assert!(load_decision_credentials(&dir, NAME).unwrap().is_none());

        save_decision_credentials(&dir, NAME, KEY).unwrap();

        let loaded = load_decision_credentials(&dir, NAME).unwrap().unwrap();
        assert_eq!(loaded.api_key, KEY);
        assert!(loaded.host.is_none());
        let path = named_auth_path(&dir, DECISION_AUTH_DIR, NAME, "json").unwrap();
        assert!(path.ends_with(format!("{AUTH_DIR}/{DECISION_AUTH_DIR}/{NAME}.json")));
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            AUTH_FILE_MODE
        );
        assert!(legacy_auth(&dir, NAME).unwrap().is_none());

        assert!(delete_decision_credentials(&dir, NAME).unwrap());
        assert!(load_decision_credentials(&dir, NAME).unwrap().is_none());
        assert!(!delete_decision_credentials(&dir, NAME).unwrap());
    }

    #[test]
    fn image_and_decision_keys_of_one_name_stay_apart() {
        const NAME: &str = "openai";
        const DECISION_KEY: &str = "sk-decision";
        const IMAGE_KEY: &str = "sk-image";

        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        save_decision_credentials(&dir, NAME, DECISION_KEY).unwrap();
        save_image_credentials(&dir, NAME, IMAGE_KEY).unwrap();

        assert_eq!(
            load_image_credentials(&dir, NAME).unwrap().unwrap().api_key,
            IMAGE_KEY
        );
        assert!(delete_image_credentials(&dir, NAME).unwrap());
        assert!(load_image_credentials(&dir, NAME).unwrap().is_none());
        assert_eq!(
            load_decision_credentials(&dir, NAME)
                .unwrap()
                .unwrap()
                .api_key,
            DECISION_KEY
        );
    }

    #[test_case("", NameError::Empty; "empty")]
    #[test_case("-tunnel", NameError::InvalidStart; "leading_hyphen")]
    #[test_case("Tunnel", NameError::InvalidStart; "uppercase")]
    #[test_case("../escape", NameError::InvalidStart; "traversal")]
    #[test_case("a/b", NameError::InvalidCharacter; "separator")]
    #[test_case("a.b", NameError::InvalidCharacter; "dot")]
    fn decision_credential_names_are_validated(name: &str, expected: NameError) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        assert_eq!(validate_name(name), Err(expected));
        assert!(matches!(
            save_decision_credentials(&dir, name, "key"),
            Err(StorageError::InvalidName(actual)) if actual == expected
        ));
        assert!(load_decision_credentials(&dir, name).is_err());
        assert!(delete_decision_credentials(&dir, name).is_err());
    }

    #[test]
    fn decision_credential_names_are_bounded() {
        assert_eq!(
            validate_name(&"x".repeat(MAX_NAME_BYTES + 1)),
            Err(NameError::TooLong)
        );
        assert!(validate_name(&"x".repeat(MAX_NAME_BYTES)).is_ok());
    }

    #[test]
    fn mcp_auth_round_trip() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let data = McpAuthData {
            tokens: Some(OAuthTokens {
                access: "acc".into(),
                refresh: "ref".into(),
                expires: 9999999999,
                account_id: None,
            }),
            ..test_mcp_data()
        };
        save_mcp_auth(&dir, &server("srv"), &data).unwrap();
        let loaded = load_mcp_auth(&dir, &server("srv"), TEST_URL).unwrap();
        assert_eq!(loaded.client_id, "client-123");
        assert_eq!(loaded.tokens.unwrap().access, "acc");
    }

    #[test_case(
        test_mcp_data(),
        "https://other.example.com"
        ; "url_mismatch"
    )]
    #[test_case(
        McpAuthData {
            client_secret: Some("s".into()),
            client_secret_expires_at: Some(1),
            ..test_mcp_data()
        },
        TEST_URL
        ; "expired_client_secret"
    )]
    fn mcp_auth_load_returns_none(data: McpAuthData, lookup_url: &str) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        save_mcp_auth(&dir, &server("srv"), &data).unwrap();
        assert!(load_mcp_auth(&dir, &server("srv"), lookup_url).is_none());
    }

    /// Two holders on one state directory, as two processes would be: the
    /// second gets nothing while the first holds the server's lock, and
    /// another server's lock stays free.
    #[test]
    fn mcp_auth_lock_holders_exclude_each_other() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let held = lock_mcp_auth(&dir, &server("srv"), Duration::ZERO).unwrap();
        assert!(held.is_some());

        assert!(
            lock_mcp_auth(&dir, &server("srv"), Duration::ZERO)
                .unwrap()
                .is_none()
        );
        assert!(
            lock_mcp_auth(&dir, &server("other"), Duration::ZERO)
                .unwrap()
                .is_some()
        );
        drop(held);
        assert!(
            lock_mcp_auth(&dir, &server("srv"), Duration::ZERO)
                .unwrap()
                .is_some()
        );
    }
}
