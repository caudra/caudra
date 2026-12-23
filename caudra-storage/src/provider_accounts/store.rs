//! One record file per provider account, `auth/accounts/<provider>/<name>.json`,
//! owner-only, beside the `<name>.lock` its writers serialize on.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{AccountIdentity, ProviderAccountId, ProviderAccountName, validate_provider_slug};
use crate::auth::{
    AUTH_DIR, AUTH_FILE_MODE, OAuthTokens, ProviderCredentials, delete_auth,
    read_private_credential, save_auth,
};
use crate::{
    StateDir, StorageError, durable_rename, exclusive_state_lock, lock_until, sync_parent_dir,
    try_exclusive_state_lock, try_shared_state_lock,
};

const PROVIDER_ACCOUNTS_DIR: &str = "accounts";
const RECORD_VERSION: u32 = 1;
const MAX_RECORD_BYTES: usize = 64 * 1024;
pub(super) const RECORD_EXTENSION: &str = "json";
pub(super) const LOCK_EXTENSION: &str = "lock";
/// Beside the provider directories, where no listing takes it for one.
const EDITS_LOCK: &str = "edits.lock";
/// Every edit holds the lock for one file write and one row, so a longer
/// wait means another process is stuck.
pub(super) const EDITS_LOCK_WAIT: Duration = Duration::from_secs(2);
/// Beside the provider directories, where no listing takes it for one.
const PENDING_RENAME: &str = "renaming.json";
const MAX_PENDING_RENAME_BYTES: usize = 4 * 1024;

/// What signs a provider account in. Tagged by `kind` so a record names its own
/// shape rather than leaving a reader to sniff fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum StoredSecret {
    #[serde(rename = "oauth")]
    OAuth(OAuthTokens),
    #[serde(rename = "api_key")]
    ApiKey(ProviderCredentials),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredProviderAccount {
    pub secret: StoredSecret,
    pub identity: AccountIdentity,
    /// Unix milliseconds of the first login, which orders the provider accounts no
    /// configuration places.
    pub created_at: u64,
}

#[derive(Serialize)]
struct RecordRef<'a> {
    version: u32,
    #[serde(flatten)]
    secret: &'a StoredSecret,
    identity: &'a AccountIdentity,
    created_at: u64,
}

#[derive(Deserialize)]
struct Record {
    version: u32,
    #[serde(flatten)]
    secret: StoredSecret,
    #[serde(default)]
    identity: AccountIdentity,
    created_at: u64,
}

pub(crate) fn provider_accounts_root(dir: &StateDir) -> PathBuf {
    dir.persistent_path()
        .join(AUTH_DIR)
        .join(PROVIDER_ACCOUNTS_DIR)
}

pub(super) fn provider_account_file(
    dir: &StateDir,
    id: &ProviderAccountId,
    extension: &str,
) -> Result<PathBuf, StorageError> {
    validate_provider_slug(&id.provider)?;
    Ok(provider_accounts_root(dir)
        .join(&id.provider)
        .join(format!("{}.{extension}", id.name)))
}

pub(super) fn record_exists(path: &Path) -> Result<bool, StorageError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn read_provider_account(
    path: &Path,
) -> Result<Option<StoredProviderAccount>, StorageError> {
    let Some(data) = read_private_credential(
        path,
        MAX_RECORD_BYTES,
        StorageError::InvalidProviderAccountRecord,
    )?
    else {
        return Ok(None);
    };
    let record: Record = serde_json::from_str(&data).map_err(|error| {
        StorageError::InvalidProviderAccountRecord(format!("{}: {error}", path.display()))
    })?;
    if record.version != RECORD_VERSION {
        return Err(StorageError::InvalidProviderAccountRecord(format!(
            "{}: record version {} is not {RECORD_VERSION}; a newer Caudra wrote it",
            path.display(),
            record.version
        )));
    }
    Ok(Some(StoredProviderAccount {
        secret: record.secret,
        identity: record.identity,
        created_at: record.created_at,
    }))
}

pub fn load_provider_account(
    dir: &StateDir,
    id: &ProviderAccountId,
) -> Result<Option<StoredProviderAccount>, StorageError> {
    read_provider_account(&provider_account_file(dir, id, RECORD_EXTENSION)?)
}

pub(super) fn provider_account_exists(
    dir: &StateDir,
    id: &ProviderAccountId,
) -> Result<bool, StorageError> {
    record_exists(&provider_account_file(dir, id, RECORD_EXTENSION)?)
}

pub fn save_provider_account(
    dir: &StateDir,
    id: &ProviderAccountId,
    provider_account: &StoredProviderAccount,
) -> Result<(), StorageError> {
    let _lock = lock_provider_account(dir, id)?;
    write_provider_account_locked(dir, id, provider_account)
}

/// For a caller already holding [`lock_provider_account`].
pub fn write_provider_account_locked(
    dir: &StateDir,
    id: &ProviderAccountId,
    provider_account: &StoredProviderAccount,
) -> Result<(), StorageError> {
    save_auth(
        &provider_account_file(dir, id, RECORD_EXTENSION)?,
        &RecordRef {
            version: RECORD_VERSION,
            secret: &provider_account.secret,
            identity: &provider_account.identity,
            created_at: provider_account.created_at,
        },
    )
}

/// Replaces a refreshed OAuth provider account's tokens and keeps who it is and when
/// it was added. For a caller already holding [`lock_provider_account`]. A refresh
/// that lost a race with logout must not bring the provider account back, so a missing
/// provider account is an error rather than a fresh record.
pub fn save_provider_account_tokens_locked(
    dir: &StateDir,
    id: &ProviderAccountId,
    tokens: &OAuthTokens,
) -> Result<(), StorageError> {
    let mut provider_account = load_provider_account(dir, id)?
        .ok_or_else(|| StorageError::NotFound(format!("provider account {id}")))?;
    if !matches!(provider_account.secret, StoredSecret::OAuth(_)) {
        return Err(StorageError::InvalidProviderAccountRecord(format!(
            "{id} holds an API key, so it has no OAuth tokens to refresh"
        )));
    }
    provider_account.secret = StoredSecret::OAuth(tokens.clone());
    write_provider_account_locked(dir, id, &provider_account)
}

pub fn lock_provider_account(dir: &StateDir, id: &ProviderAccountId) -> Result<File, StorageError> {
    exclusive_state_lock(
        &provider_account_file(dir, id, LOCK_EXTENSION)?,
        AUTH_FILE_MODE,
    )
}

pub fn try_lock_provider_account(
    dir: &StateDir,
    id: &ProviderAccountId,
) -> Result<Option<File>, StorageError> {
    try_exclusive_state_lock(
        &provider_account_file(dir, id, LOCK_EXTENSION)?,
        AUTH_FILE_MODE,
    )
}

/// Holds every other change of the provider accounts' order, strategy, thresholds or
/// selection, in this process and any other on the same state directory,
/// until dropped, so a change checked against a revision cannot interleave
/// with another. Waits a moment, then refuses with
/// [`StorageError::ProviderAccountsBusy`].
pub fn lock_provider_account_edits(dir: &StateDir) -> Result<File, StorageError> {
    let path = provider_accounts_root(dir).join(EDITS_LOCK);
    lock_until(Instant::now() + EDITS_LOCK_WAIT, || {
        try_exclusive_state_lock(&path, AUTH_FILE_MODE)
    })?
    .ok_or(StorageError::ProviderAccountsBusy)
}

/// Holds every change [`lock_provider_account_edits`] guards off until
/// dropped, for a reader that must never see one half made, such as a
/// rename between its steps. Readers share it. Waits as long as an edit
/// would, then answers `None`.
pub fn share_provider_account_edits(dir: &StateDir) -> Result<Option<File>, StorageError> {
    let path = provider_accounts_root(dir).join(EDITS_LOCK);
    lock_until(Instant::now() + EDITS_LOCK_WAIT, || {
        try_shared_state_lock(&path, AUTH_FILE_MODE)
    })
}

/// [`lock_provider_account_edits`] without waiting: `None` while another
/// change holds it.
pub fn try_lock_provider_account_edits(dir: &StateDir) -> Result<Option<File>, StorageError> {
    try_exclusive_state_lock(
        &provider_accounts_root(dir).join(EDITS_LOCK),
        AUTH_FILE_MODE,
    )
}

pub fn delete_provider_account(
    dir: &StateDir,
    id: &ProviderAccountId,
) -> Result<bool, StorageError> {
    let _lock = lock_provider_account(dir, id)?;
    delete_auth(&provider_account_file(dir, id, RECORD_EXTENSION)?)
}

pub fn rename_provider_account(
    dir: &StateDir,
    provider: &str,
    from: &ProviderAccountName,
    to: &ProviderAccountName,
) -> Result<(), StorageError> {
    move_record(
        dir,
        &ProviderAccountId::new(provider, from.clone()),
        &ProviderAccountId::new(provider, to.clone()),
    )
}

/// Moves every provider account stored for `from` to `to`, keeping each
/// name, and answers how many moved. Refuses before moving any while `to`
/// stores one of the same name, so a second run moves nothing.
pub fn move_provider_accounts(dir: &StateDir, from: &str, to: &str) -> Result<usize, StorageError> {
    validate_provider_slug(to)?;
    let names: Vec<ProviderAccountName> = list_provider_accounts(dir, from)?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    for name in &names {
        let target = ProviderAccountId::new(to, name.clone());
        if provider_account_exists(dir, &target)? {
            return Err(StorageError::ProviderAccountExists(target.to_string()));
        }
    }
    for name in &names {
        let source = ProviderAccountId::new(from, name.clone());
        move_record(dir, &source, &ProviderAccountId::new(to, name.clone()))?;
        let _ = fs::remove_file(provider_account_file(dir, &source, LOCK_EXTENSION)?);
    }
    let _ = fs::remove_dir(provider_accounts_root(dir).join(from));
    Ok(names.len())
}

/// Both locks are taken in id order, so two moves of the same pair in
/// opposite directions cannot deadlock.
fn move_record(
    dir: &StateDir,
    source: &ProviderAccountId,
    target: &ProviderAccountId,
) -> Result<(), StorageError> {
    if source == target {
        return Err(StorageError::ProviderAccountExists(target.to_string()));
    }
    let (first, second) = if source < target {
        (source, target)
    } else {
        (target, source)
    };
    let _first = lock_provider_account(dir, first)?;
    let _second = lock_provider_account(dir, second)?;
    let destination = provider_account_file(dir, target, RECORD_EXTENSION)?;
    if record_exists(&destination)? {
        return Err(StorageError::ProviderAccountExists(target.to_string()));
    }
    let origin = provider_account_file(dir, source, RECORD_EXTENSION)?;
    if !record_exists(&origin)? {
        return Err(StorageError::NotFound(format!("provider account {source}")));
    }
    durable_rename(&origin, &destination)?;
    sync_parent_dir(&destination);
    Ok(())
}

/// A rename of a provider account that began and has not finished every
/// step, kept on disk so the next rename can tell an interrupted one from a
/// name in use and finish it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRename {
    pub provider: String,
    pub from: ProviderAccountName,
    pub to: ProviderAccountName,
}

fn pending_rename_file(dir: &StateDir) -> PathBuf {
    provider_accounts_root(dir).join(PENDING_RENAME)
}

/// Records `rename` before its first change. For a caller holding
/// [`lock_provider_account_edits`].
pub fn begin_provider_account_rename(
    dir: &StateDir,
    rename: &PendingRename,
) -> Result<(), StorageError> {
    validate_provider_slug(&rename.provider)?;
    save_auth(&pending_rename_file(dir), rename)
}

pub fn pending_provider_account_rename(
    dir: &StateDir,
) -> Result<Option<PendingRename>, StorageError> {
    let path = pending_rename_file(dir);
    let Some(data) = read_private_credential(
        &path,
        MAX_PENDING_RENAME_BYTES,
        StorageError::InvalidProviderAccountRecord,
    )?
    else {
        return Ok(None);
    };
    let rename: PendingRename = serde_json::from_str(&data).map_err(|error| {
        StorageError::InvalidProviderAccountRecord(format!("{}: {error}", path.display()))
    })?;
    validate_provider_slug(&rename.provider)?;
    Ok(Some(rename))
}

pub fn end_provider_account_rename(dir: &StateDir) -> Result<(), StorageError> {
    let path = pending_rename_file(dir);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => {
            sync_parent_dir(&path);
            Ok(())
        }
    }
}

/// Oldest first, then by name. An unreadable entry is skipped with a warning
/// so one damaged file does not hide every other provider account.
pub fn list_provider_accounts(
    dir: &StateDir,
    provider: &str,
) -> Result<Vec<(ProviderAccountName, StoredProviderAccount)>, StorageError> {
    validate_provider_slug(provider)?;
    let mut provider_accounts = Vec::new();
    for path in record_paths(&provider_accounts_root(dir).join(provider))? {
        match read_entry(&path) {
            Ok(Some(entry)) => provider_accounts.push(entry),
            Ok(None) => {}
            Err(error) => {
                warn!(path = %path.display(), %error, "skipping an unreadable provider account");
            }
        }
    }
    provider_accounts.sort_by(|(left_name, left), (right_name, right)| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left_name.cmp(right_name))
    });
    Ok(provider_accounts)
}

/// Providers with at least one stored provider account, sorted.
pub fn list_providers_with_accounts(dir: &StateDir) -> Result<Vec<String>, StorageError> {
    let entries = match fs::read_dir(provider_accounts_root(dir)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut providers = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(provider) = entry.file_name().into_string() else {
            continue;
        };
        if entry.file_type()?.is_dir()
            && validate_provider_slug(&provider).is_ok()
            && !record_paths(&entry.path())?.is_empty()
        {
            providers.push(provider);
        }
    }
    providers.sort();
    Ok(providers)
}

fn record_paths(directory: &Path) -> Result<Vec<PathBuf>, StorageError> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension() == Some(OsStr::new(RECORD_EXTENSION)) {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn read_entry(
    path: &Path,
) -> Result<Option<(ProviderAccountName, StoredProviderAccount)>, StorageError> {
    let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or_default();
    let name = ProviderAccountName::new(stem)?;
    Ok(read_provider_account(path)?.map(|provider_account| (name, provider_account)))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const PROVIDER: &str = "anthropic";
    const OTHER_PROVIDER: &str = "openai";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const TEAM: &str = "team";
    const ACCESS: &str = "access-token";
    const REFRESHED_ACCESS: &str = "refreshed-access-token";
    const REFRESH: &str = "refresh-token";
    const EXPIRES: u64 = 9_999_999_999_999;
    const OPENAI_ACCOUNT: &str = "acct_123";
    const API_KEY: &str = "sk-ant-test-key";
    const HOST: &str = "https://gateway.example.com";
    const EMAIL: &str = "jane@example.com";
    const CREATED_AT: u64 = 1_767_225_600_000;
    #[cfg(unix)]
    const OWNER_ONLY: u32 = 0o600;
    #[cfg(unix)]
    const GROUP_READABLE: u32 = 0o640;
    #[cfg(unix)]
    const MODE_MASK: u32 = 0o777;
    const ROUND_TRIPS: &str = "a stored provider account must load back exactly as written";
    const KIND_TAGGED: &str = "a record must name its own kind";
    const REFUSED: &str = "an unsafe provider account file must be refused, not read";
    const TARGET_KEPT: &str = "a refused rename must leave both provider accounts as they were";
    const LIST_ORDER: &str = "provider accounts list oldest first, then by name";
    const TOKENS_KEEP_IDENTITY: &str = "refreshed tokens must keep identity and created_at";

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, dir)
    }

    fn id(provider: &str, name: &str) -> ProviderAccountId {
        ProviderAccountId::new(provider, ProviderAccountName::new(name).unwrap())
    }

    fn tokens(access: &str) -> OAuthTokens {
        OAuthTokens {
            access: access.into(),
            refresh: REFRESH.into(),
            expires: EXPIRES,
            refresh_expires: None,
            account_id: Some(OPENAI_ACCOUNT.into()),
        }
    }

    fn oauth(created_at: u64) -> StoredProviderAccount {
        StoredProviderAccount {
            secret: StoredSecret::OAuth(tokens(ACCESS)),
            identity: AccountIdentity {
                email: Some(EMAIL.into()),
                ..AccountIdentity::default()
            },
            created_at,
        }
    }

    fn api_key(created_at: u64) -> StoredProviderAccount {
        StoredProviderAccount {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key: API_KEY.into(),
                host: Some(HOST.into()),
                origin: None,
            }),
            identity: AccountIdentity::default(),
            created_at,
        }
    }

    fn record_path(dir: &StateDir, provider_account: &ProviderAccountId) -> PathBuf {
        provider_account_file(dir, provider_account, RECORD_EXTENSION).unwrap()
    }

    #[test_case(oauth(CREATED_AT), "oauth" ; "oauth")]
    #[test_case(api_key(CREATED_AT), "api_key" ; "api_key")]
    fn provider_accounts_round_trip_tagged_by_kind(
        provider_account: StoredProviderAccount,
        kind: &str,
    ) {
        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);

        save_provider_account(&dir, &provider_account_id, &provider_account).unwrap();

        assert_eq!(
            load_provider_account(&dir, &provider_account_id).unwrap(),
            Some(provider_account),
            "{ROUND_TRIPS}"
        );
        let path = record_path(&dir, &provider_account_id);
        let written: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["kind"], kind, "{KIND_TAGGED}");
        assert_eq!(written["version"], RECORD_VERSION, "{KIND_TAGGED}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & MODE_MASK,
                OWNER_ONLY
            );
        }
    }

    #[test]
    fn a_login_saved_without_its_end_loads() {
        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        save_provider_account(&dir, &provider_account_id, &oauth(CREATED_AT)).unwrap();
        let written = fs::read_to_string(record_path(&dir, &provider_account_id)).unwrap();
        assert!(!written.contains("refresh_expires"));

        let loaded = load_provider_account(&dir, &provider_account_id).unwrap();

        let StoredSecret::OAuth(tokens) = loaded.unwrap().secret else {
            panic!("expected a login");
        };
        assert_eq!(tokens.refresh_expires, None);
    }

    #[test]
    fn missing_provider_accounts_load_as_none() {
        let (_temp, dir) = state();
        assert_eq!(
            load_provider_account(&dir, &id(PROVIDER, PERSONAL)).unwrap(),
            None
        );
    }

    #[test_case(".." ; "parent")]
    #[test_case("a/b" ; "separator")]
    fn provider_slugs_are_validated_before_any_path(provider: &str) {
        let (_temp, dir) = state();
        assert!(matches!(
            save_provider_account(&dir, &id(provider, PERSONAL), &oauth(CREATED_AT)),
            Err(StorageError::InvalidProviderSlug(_))
        ));
        assert!(matches!(
            list_provider_accounts(&dir, provider),
            Err(StorageError::InvalidProviderSlug(_))
        ));
    }

    #[test]
    fn unsupported_versions_are_refused() {
        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        save_provider_account(&dir, &provider_account_id, &api_key(CREATED_AT)).unwrap();
        let path = record_path(&dir, &provider_account_id);
        let mut record: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        record["version"] = json!(RECORD_VERSION + 1);
        save_auth(&path, &record).unwrap();

        assert!(matches!(
            load_provider_account(&dir, &provider_account_id),
            Err(StorageError::InvalidProviderAccountRecord(_))
        ));
    }

    #[test]
    fn oversized_records_are_refused() {
        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        let mut provider_account = oauth(CREATED_AT);
        provider_account.identity.organization = Some("x".repeat(MAX_RECORD_BYTES));

        save_provider_account(&dir, &provider_account_id, &provider_account).unwrap();

        assert!(
            matches!(
                load_provider_account(&dir, &provider_account_id),
                Err(StorageError::InvalidProviderAccountRecord(_))
            ),
            "{REFUSED}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn group_readable_records_are_refused() {
        use std::os::unix::fs::PermissionsExt;

        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        save_provider_account(&dir, &provider_account_id, &oauth(CREATED_AT)).unwrap();
        fs::set_permissions(
            record_path(&dir, &provider_account_id),
            fs::Permissions::from_mode(GROUP_READABLE),
        )
        .unwrap();

        assert!(
            matches!(
                load_provider_account(&dir, &provider_account_id),
                Err(StorageError::InvalidProviderAccountRecord(_))
            ),
            "{REFUSED}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_records_are_refused() {
        use std::os::unix::fs::symlink;

        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        let target = id(PROVIDER, WORK);
        save_provider_account(&dir, &target, &oauth(CREATED_AT)).unwrap();
        symlink(
            record_path(&dir, &target),
            record_path(&dir, &provider_account_id),
        )
        .unwrap();

        assert!(
            matches!(
                load_provider_account(&dir, &provider_account_id),
                Err(StorageError::InvalidProviderAccountRecord(_))
            ),
            "{REFUSED}"
        );
    }

    #[test]
    fn refreshed_tokens_keep_identity_and_creation() {
        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        let provider_account = oauth(CREATED_AT);
        save_provider_account(&dir, &provider_account_id, &provider_account).unwrap();

        let _lock = lock_provider_account(&dir, &provider_account_id).unwrap();
        save_provider_account_tokens_locked(&dir, &provider_account_id, &tokens(REFRESHED_ACCESS))
            .unwrap();

        assert_eq!(
            load_provider_account(&dir, &provider_account_id).unwrap(),
            Some(StoredProviderAccount {
                secret: StoredSecret::OAuth(tokens(REFRESHED_ACCESS)),
                ..provider_account
            }),
            "{TOKENS_KEEP_IDENTITY}"
        );
    }

    #[test_case(None ; "missing")]
    #[test_case(Some(api_key(CREATED_AT)) ; "api_key")]
    fn refreshed_tokens_need_an_oauth_account(existing: Option<StoredProviderAccount>) {
        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        if let Some(provider_account) = &existing {
            save_provider_account(&dir, &provider_account_id, provider_account).unwrap();
        }

        assert!(
            save_provider_account_tokens_locked(&dir, &provider_account_id, &tokens(ACCESS))
                .is_err()
        );
        assert_eq!(
            load_provider_account(&dir, &provider_account_id).unwrap(),
            existing
        );
    }

    /// Two holders on one state directory, as two processes would be: the
    /// second waits, then refuses while the first still holds it.
    #[test]
    fn provider_account_edits_wait_for_each_other() {
        let (_temp, dir) = state();
        let held = lock_provider_account_edits(&dir).unwrap();

        assert!(matches!(
            lock_provider_account_edits(&dir),
            Err(StorageError::ProviderAccountsBusy)
        ));
        drop(held);
        assert!(lock_provider_account_edits(&dir).is_ok());
    }

    #[test]
    fn try_lock_reports_a_held_lock() {
        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        let held = lock_provider_account(&dir, &provider_account_id).unwrap();

        assert!(
            try_lock_provider_account(&dir, &provider_account_id)
                .unwrap()
                .is_none()
        );
        drop(held);
        assert!(
            try_lock_provider_account(&dir, &provider_account_id)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn delete_reports_whether_a_provider_account_was_removed() {
        let (_temp, dir) = state();
        let provider_account_id = id(PROVIDER, PERSONAL);
        save_provider_account(&dir, &provider_account_id, &oauth(CREATED_AT)).unwrap();

        assert!(delete_provider_account(&dir, &provider_account_id).unwrap());
        assert_eq!(
            load_provider_account(&dir, &provider_account_id).unwrap(),
            None
        );
        assert!(!delete_provider_account(&dir, &provider_account_id).unwrap());
    }

    #[test]
    fn rename_moves_the_record() {
        let (_temp, dir) = state();
        let from = ProviderAccountName::new(PERSONAL).unwrap();
        let to = ProviderAccountName::new(TEAM).unwrap();
        let provider_account = oauth(CREATED_AT);
        save_provider_account(&dir, &id(PROVIDER, PERSONAL), &provider_account).unwrap();

        rename_provider_account(&dir, PROVIDER, &from, &to).unwrap();

        assert_eq!(
            load_provider_account(&dir, &id(PROVIDER, PERSONAL)).unwrap(),
            None
        );
        assert_eq!(
            load_provider_account(&dir, &id(PROVIDER, TEAM)).unwrap(),
            Some(provider_account)
        );
    }

    #[test_case(PERSONAL, WORK ; "existing_target")]
    #[test_case(PERSONAL, PERSONAL ; "same_name")]
    fn rename_refuses_an_existing_target(from: &str, to: &str) {
        let (_temp, dir) = state();
        save_provider_account(&dir, &id(PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        save_provider_account(&dir, &id(PROVIDER, WORK), &api_key(CREATED_AT)).unwrap();

        let result = rename_provider_account(
            &dir,
            PROVIDER,
            &ProviderAccountName::new(from).unwrap(),
            &ProviderAccountName::new(to).unwrap(),
        );

        assert!(
            matches!(&result, Err(StorageError::ProviderAccountExists(target)) if *target == id(PROVIDER, to).to_string()),
            "{result:?}"
        );
        assert_eq!(
            load_provider_account(&dir, &id(PROVIDER, PERSONAL)).unwrap(),
            Some(oauth(CREATED_AT)),
            "{TARGET_KEPT}"
        );
        assert_eq!(
            load_provider_account(&dir, &id(PROVIDER, WORK)).unwrap(),
            Some(api_key(CREATED_AT)),
            "{TARGET_KEPT}"
        );
    }

    #[test]
    fn moving_a_provider_takes_every_account_and_leaves_no_directory() {
        let (_temp, dir) = state();
        save_provider_account(&dir, &id(PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        save_provider_account(&dir, &id(PROVIDER, WORK), &api_key(CREATED_AT)).unwrap();

        let moved = move_provider_accounts(&dir, PROVIDER, OTHER_PROVIDER).unwrap();
        let again = move_provider_accounts(&dir, PROVIDER, OTHER_PROVIDER).unwrap();

        assert_eq!((moved, again), (2, 0));
        assert_eq!(list_provider_accounts(&dir, PROVIDER).unwrap(), Vec::new());
        assert_eq!(
            load_provider_account(&dir, &id(OTHER_PROVIDER, WORK)).unwrap(),
            Some(api_key(CREATED_AT))
        );
        assert!(!provider_accounts_root(&dir).join(PROVIDER).exists());
    }

    #[test]
    fn moving_a_provider_onto_an_account_of_the_same_name_moves_none() {
        let (_temp, dir) = state();
        save_provider_account(&dir, &id(PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        save_provider_account(&dir, &id(PROVIDER, WORK), &oauth(CREATED_AT)).unwrap();
        save_provider_account(&dir, &id(OTHER_PROVIDER, WORK), &api_key(CREATED_AT)).unwrap();

        let refused = move_provider_accounts(&dir, PROVIDER, OTHER_PROVIDER);

        assert!(
            matches!(refused, Err(StorageError::ProviderAccountExists(_))),
            "{refused:?}"
        );
        assert_eq!(
            list_provider_accounts(&dir, PROVIDER).unwrap().len(),
            2,
            "{TARGET_KEPT}"
        );
    }

    #[test]
    fn rename_of_a_missing_provider_account_is_not_found() {
        let (_temp, dir) = state();
        assert!(matches!(
            rename_provider_account(
                &dir,
                PROVIDER,
                &ProviderAccountName::new(PERSONAL).unwrap(),
                &ProviderAccountName::new(TEAM).unwrap(),
            ),
            Err(StorageError::NotFound(_))
        ));
    }

    #[test]
    fn provider_accounts_list_oldest_first_then_by_name_skipping_unreadable() {
        let (_temp, dir) = state();
        save_provider_account(&dir, &id(PROVIDER, WORK), &oauth(CREATED_AT)).unwrap();
        save_provider_account(&dir, &id(PROVIDER, TEAM), &api_key(CREATED_AT + 1)).unwrap();
        save_provider_account(&dir, &id(PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        let broken = id(PROVIDER, "broken");
        save_provider_account(&dir, &broken, &oauth(CREATED_AT)).unwrap();
        save_auth(
            &record_path(&dir, &broken),
            &json!({"version": RECORD_VERSION}),
        )
        .unwrap();

        let names: Vec<String> = list_provider_accounts(&dir, PROVIDER)
            .unwrap()
            .into_iter()
            .map(|(name, _)| name.to_string())
            .collect();

        assert_eq!(names, [PERSONAL, WORK, TEAM], "{LIST_ORDER}");
        assert!(
            list_provider_accounts(&dir, OTHER_PROVIDER)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn providers_list_only_those_with_accounts() {
        let (_temp, dir) = state();
        save_provider_account(&dir, &id(OTHER_PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        save_provider_account(&dir, &id(PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        let removed = id("mistral", PERSONAL);
        save_provider_account(&dir, &removed, &api_key(CREATED_AT)).unwrap();
        delete_provider_account(&dir, &removed).unwrap();

        assert_eq!(
            list_providers_with_accounts(&dir).unwrap(),
            [PROVIDER, OTHER_PROVIDER]
        );
    }
}
