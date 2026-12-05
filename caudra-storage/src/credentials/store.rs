//! One credential file per named credential, `auth/credentials/<provider>/<name>.json`,
//! owner-only, beside the `<name>.lock` its writers serialize on.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{AccountIdentity, CredentialId, CredentialName, validate_provider_slug};
use crate::auth::{
    AUTH_DIR, AUTH_FILE_MODE, OAuthTokens, ProviderCredentials, delete_auth,
    read_private_credential, save_auth,
};
use crate::{
    StateDir, StorageError, durable_rename, exclusive_state_lock, lock_until, sync_parent_dir,
    try_exclusive_state_lock,
};

const CREDENTIALS_DIR: &str = "credentials";
const RECORD_VERSION: u32 = 1;
const MAX_RECORD_BYTES: usize = 64 * 1024;
pub(super) const RECORD_EXTENSION: &str = "json";
pub(super) const LOCK_EXTENSION: &str = "lock";
/// Beside the provider directories, where no listing takes it for one.
const EDITS_LOCK: &str = "edits.lock";
/// Every edit holds the lock for one file write and one row, so a longer
/// wait means another process is stuck.
pub(super) const EDITS_LOCK_WAIT: Duration = Duration::from_secs(2);

/// What signs a credential in. Tagged by `kind` so a record names its own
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
pub struct StoredCredential {
    pub secret: StoredSecret,
    pub identity: AccountIdentity,
    /// Unix milliseconds of the first login, which orders the credentials no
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

pub(super) fn credentials_root(dir: &StateDir) -> PathBuf {
    dir.persistent_path().join(AUTH_DIR).join(CREDENTIALS_DIR)
}

pub(super) fn credential_file(
    dir: &StateDir,
    id: &CredentialId,
    extension: &str,
) -> Result<PathBuf, StorageError> {
    validate_provider_slug(&id.provider)?;
    Ok(credentials_root(dir)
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

fn read_credential(path: &Path) -> Result<Option<StoredCredential>, StorageError> {
    let Some(data) = read_private_credential(
        path,
        MAX_RECORD_BYTES,
        StorageError::InvalidCredentialRecord,
    )?
    else {
        return Ok(None);
    };
    let record: Record = serde_json::from_str(&data).map_err(|error| {
        StorageError::InvalidCredentialRecord(format!("{}: {error}", path.display()))
    })?;
    if record.version != RECORD_VERSION {
        return Err(StorageError::InvalidCredentialRecord(format!(
            "{}: record version {} is not {RECORD_VERSION}; a newer Caudra wrote it",
            path.display(),
            record.version
        )));
    }
    Ok(Some(StoredCredential {
        secret: record.secret,
        identity: record.identity,
        created_at: record.created_at,
    }))
}

pub fn load_credential(
    dir: &StateDir,
    id: &CredentialId,
) -> Result<Option<StoredCredential>, StorageError> {
    read_credential(&credential_file(dir, id, RECORD_EXTENSION)?)
}

pub(super) fn credential_exists(dir: &StateDir, id: &CredentialId) -> Result<bool, StorageError> {
    record_exists(&credential_file(dir, id, RECORD_EXTENSION)?)
}

pub fn save_credential(
    dir: &StateDir,
    id: &CredentialId,
    credential: &StoredCredential,
) -> Result<(), StorageError> {
    let _lock = lock_credential(dir, id)?;
    write_credential_locked(dir, id, credential)
}

/// For a caller already holding [`lock_credential`].
pub fn write_credential_locked(
    dir: &StateDir,
    id: &CredentialId,
    credential: &StoredCredential,
) -> Result<(), StorageError> {
    save_auth(
        &credential_file(dir, id, RECORD_EXTENSION)?,
        &RecordRef {
            version: RECORD_VERSION,
            secret: &credential.secret,
            identity: &credential.identity,
            created_at: credential.created_at,
        },
    )
}

/// Replaces a refreshed OAuth credential's tokens and keeps who it is and when
/// it was added. For a caller already holding [`lock_credential`]. A refresh
/// that lost a race with logout must not bring the credential back, so a missing
/// credential is an error rather than a fresh record.
pub fn save_credential_tokens_locked(
    dir: &StateDir,
    id: &CredentialId,
    tokens: &OAuthTokens,
) -> Result<(), StorageError> {
    let mut credential = load_credential(dir, id)?
        .ok_or_else(|| StorageError::NotFound(format!("credential {id}")))?;
    if !matches!(credential.secret, StoredSecret::OAuth(_)) {
        return Err(StorageError::InvalidCredentialRecord(format!(
            "{id} holds an API key, so it has no OAuth tokens to refresh"
        )));
    }
    credential.secret = StoredSecret::OAuth(tokens.clone());
    write_credential_locked(dir, id, &credential)
}

pub fn lock_credential(dir: &StateDir, id: &CredentialId) -> Result<File, StorageError> {
    exclusive_state_lock(&credential_file(dir, id, LOCK_EXTENSION)?, AUTH_FILE_MODE)
}

pub fn try_lock_credential(
    dir: &StateDir,
    id: &CredentialId,
) -> Result<Option<File>, StorageError> {
    try_exclusive_state_lock(&credential_file(dir, id, LOCK_EXTENSION)?, AUTH_FILE_MODE)
}

/// Holds every other change of the credentials' order, strategy, thresholds or
/// selection, in this process and any other on the same state directory,
/// until dropped, so a change checked against a revision cannot interleave
/// with another. Waits a moment, then refuses with
/// [`StorageError::CredentialsBusy`].
pub fn lock_credential_edits(dir: &StateDir) -> Result<File, StorageError> {
    let path = credentials_root(dir).join(EDITS_LOCK);
    lock_until(Instant::now() + EDITS_LOCK_WAIT, || {
        try_exclusive_state_lock(&path, AUTH_FILE_MODE)
    })?
    .ok_or(StorageError::CredentialsBusy)
}

pub fn delete_credential(dir: &StateDir, id: &CredentialId) -> Result<bool, StorageError> {
    let _lock = lock_credential(dir, id)?;
    delete_auth(&credential_file(dir, id, RECORD_EXTENSION)?)
}

/// Both locks are taken in name order, so two renames of the same pair in
/// opposite directions cannot deadlock.
pub fn rename_credential(
    dir: &StateDir,
    provider: &str,
    from: &CredentialName,
    to: &CredentialName,
) -> Result<(), StorageError> {
    let source = CredentialId::new(provider, from.clone());
    let target = CredentialId::new(provider, to.clone());
    if from == to {
        return Err(StorageError::CredentialExists(target.to_string()));
    }
    let (first, second) = if from < to {
        (&source, &target)
    } else {
        (&target, &source)
    };
    let _first = lock_credential(dir, first)?;
    let _second = lock_credential(dir, second)?;
    let destination = credential_file(dir, &target, RECORD_EXTENSION)?;
    if record_exists(&destination)? {
        return Err(StorageError::CredentialExists(target.to_string()));
    }
    let origin = credential_file(dir, &source, RECORD_EXTENSION)?;
    if !record_exists(&origin)? {
        return Err(StorageError::NotFound(format!("credential {source}")));
    }
    durable_rename(&origin, &destination)?;
    sync_parent_dir(&destination);
    Ok(())
}

/// Oldest first, then by name. An unreadable entry is skipped with a warning
/// so one damaged file does not hide every other credential.
pub fn list_credentials(
    dir: &StateDir,
    provider: &str,
) -> Result<Vec<(CredentialName, StoredCredential)>, StorageError> {
    validate_provider_slug(provider)?;
    let mut credentials = Vec::new();
    for path in record_paths(&credentials_root(dir).join(provider))? {
        match read_entry(&path) {
            Ok(Some(entry)) => credentials.push(entry),
            Ok(None) => {}
            Err(error) => {
                warn!(path = %path.display(), %error, "skipping an unreadable credential");
            }
        }
    }
    credentials.sort_by(|(left_name, left), (right_name, right)| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left_name.cmp(right_name))
    });
    Ok(credentials)
}

/// Providers with at least one stored credential, sorted.
pub fn list_credential_providers(dir: &StateDir) -> Result<Vec<String>, StorageError> {
    let entries = match fs::read_dir(credentials_root(dir)) {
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

fn read_entry(path: &Path) -> Result<Option<(CredentialName, StoredCredential)>, StorageError> {
    let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or_default();
    let name = CredentialName::new(stem)?;
    Ok(read_credential(path)?.map(|credential| (name, credential)))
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
    const ROUND_TRIPS: &str = "a stored credential must load back exactly as written";
    const KIND_TAGGED: &str = "a record must name its own kind";
    const REFUSED: &str = "an unsafe credential file must be refused, not read";
    const TARGET_KEPT: &str = "a refused rename must leave both credentials as they were";
    const LIST_ORDER: &str = "credentials list oldest first, then by name";
    const TOKENS_KEEP_IDENTITY: &str = "refreshed tokens must keep identity and created_at";

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, dir)
    }

    fn id(provider: &str, name: &str) -> CredentialId {
        CredentialId::new(provider, CredentialName::new(name).unwrap())
    }

    fn tokens(access: &str) -> OAuthTokens {
        OAuthTokens {
            access: access.into(),
            refresh: REFRESH.into(),
            expires: EXPIRES,
            account_id: Some(OPENAI_ACCOUNT.into()),
        }
    }

    fn oauth(created_at: u64) -> StoredCredential {
        StoredCredential {
            secret: StoredSecret::OAuth(tokens(ACCESS)),
            identity: AccountIdentity {
                email: Some(EMAIL.into()),
                ..AccountIdentity::default()
            },
            created_at,
        }
    }

    fn api_key(created_at: u64) -> StoredCredential {
        StoredCredential {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key: API_KEY.into(),
                host: Some(HOST.into()),
                origin: None,
            }),
            identity: AccountIdentity::default(),
            created_at,
        }
    }

    fn record_path(dir: &StateDir, credential: &CredentialId) -> PathBuf {
        credential_file(dir, credential, RECORD_EXTENSION).unwrap()
    }

    #[test_case(oauth(CREATED_AT), "oauth" ; "oauth")]
    #[test_case(api_key(CREATED_AT), "api_key" ; "api_key")]
    fn credentials_round_trip_tagged_by_kind(credential: StoredCredential, kind: &str) {
        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);

        save_credential(&dir, &credential_id, &credential).unwrap();

        assert_eq!(
            load_credential(&dir, &credential_id).unwrap(),
            Some(credential),
            "{ROUND_TRIPS}"
        );
        let path = record_path(&dir, &credential_id);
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
    fn missing_credentials_load_as_none() {
        let (_temp, dir) = state();
        assert_eq!(
            load_credential(&dir, &id(PROVIDER, PERSONAL)).unwrap(),
            None
        );
    }

    #[test_case(".." ; "parent")]
    #[test_case("a/b" ; "separator")]
    fn provider_slugs_are_validated_before_any_path(provider: &str) {
        let (_temp, dir) = state();
        assert!(matches!(
            save_credential(&dir, &id(provider, PERSONAL), &oauth(CREATED_AT)),
            Err(StorageError::InvalidProviderSlug(_))
        ));
        assert!(matches!(
            list_credentials(&dir, provider),
            Err(StorageError::InvalidProviderSlug(_))
        ));
    }

    #[test]
    fn unsupported_versions_are_refused() {
        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);
        save_credential(&dir, &credential_id, &api_key(CREATED_AT)).unwrap();
        let path = record_path(&dir, &credential_id);
        let mut record: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        record["version"] = json!(RECORD_VERSION + 1);
        save_auth(&path, &record).unwrap();

        assert!(matches!(
            load_credential(&dir, &credential_id),
            Err(StorageError::InvalidCredentialRecord(_))
        ));
    }

    #[test]
    fn oversized_records_are_refused() {
        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);
        let mut credential = oauth(CREATED_AT);
        credential.identity.organization = Some("x".repeat(MAX_RECORD_BYTES));

        save_credential(&dir, &credential_id, &credential).unwrap();

        assert!(
            matches!(
                load_credential(&dir, &credential_id),
                Err(StorageError::InvalidCredentialRecord(_))
            ),
            "{REFUSED}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn group_readable_records_are_refused() {
        use std::os::unix::fs::PermissionsExt;

        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);
        save_credential(&dir, &credential_id, &oauth(CREATED_AT)).unwrap();
        fs::set_permissions(
            record_path(&dir, &credential_id),
            fs::Permissions::from_mode(GROUP_READABLE),
        )
        .unwrap();

        assert!(
            matches!(
                load_credential(&dir, &credential_id),
                Err(StorageError::InvalidCredentialRecord(_))
            ),
            "{REFUSED}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_records_are_refused() {
        use std::os::unix::fs::symlink;

        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);
        let target = id(PROVIDER, WORK);
        save_credential(&dir, &target, &oauth(CREATED_AT)).unwrap();
        symlink(
            record_path(&dir, &target),
            record_path(&dir, &credential_id),
        )
        .unwrap();

        assert!(
            matches!(
                load_credential(&dir, &credential_id),
                Err(StorageError::InvalidCredentialRecord(_))
            ),
            "{REFUSED}"
        );
    }

    #[test]
    fn refreshed_tokens_keep_identity_and_creation() {
        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);
        let credential = oauth(CREATED_AT);
        save_credential(&dir, &credential_id, &credential).unwrap();

        let _lock = lock_credential(&dir, &credential_id).unwrap();
        save_credential_tokens_locked(&dir, &credential_id, &tokens(REFRESHED_ACCESS)).unwrap();

        assert_eq!(
            load_credential(&dir, &credential_id).unwrap(),
            Some(StoredCredential {
                secret: StoredSecret::OAuth(tokens(REFRESHED_ACCESS)),
                ..credential
            }),
            "{TOKENS_KEEP_IDENTITY}"
        );
    }

    #[test_case(None ; "missing")]
    #[test_case(Some(api_key(CREATED_AT)) ; "api_key")]
    fn refreshed_tokens_need_an_oauth_credential(existing: Option<StoredCredential>) {
        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);
        if let Some(credential) = &existing {
            save_credential(&dir, &credential_id, credential).unwrap();
        }

        assert!(save_credential_tokens_locked(&dir, &credential_id, &tokens(ACCESS)).is_err());
        assert_eq!(load_credential(&dir, &credential_id).unwrap(), existing);
    }

    /// Two holders on one state directory, as two processes would be: the
    /// second waits, then refuses while the first still holds it.
    #[test]
    fn credential_edits_wait_for_each_other() {
        let (_temp, dir) = state();
        let held = lock_credential_edits(&dir).unwrap();

        assert!(matches!(
            lock_credential_edits(&dir),
            Err(StorageError::CredentialsBusy)
        ));
        drop(held);
        assert!(lock_credential_edits(&dir).is_ok());
    }

    #[test]
    fn try_lock_reports_a_held_lock() {
        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);
        let held = lock_credential(&dir, &credential_id).unwrap();

        assert!(try_lock_credential(&dir, &credential_id).unwrap().is_none());
        drop(held);
        assert!(try_lock_credential(&dir, &credential_id).unwrap().is_some());
    }

    #[test]
    fn delete_reports_whether_a_credential_was_removed() {
        let (_temp, dir) = state();
        let credential_id = id(PROVIDER, PERSONAL);
        save_credential(&dir, &credential_id, &oauth(CREATED_AT)).unwrap();

        assert!(delete_credential(&dir, &credential_id).unwrap());
        assert_eq!(load_credential(&dir, &credential_id).unwrap(), None);
        assert!(!delete_credential(&dir, &credential_id).unwrap());
    }

    #[test]
    fn rename_moves_the_record() {
        let (_temp, dir) = state();
        let from = CredentialName::new(PERSONAL).unwrap();
        let to = CredentialName::new(TEAM).unwrap();
        let credential = oauth(CREATED_AT);
        save_credential(&dir, &id(PROVIDER, PERSONAL), &credential).unwrap();

        rename_credential(&dir, PROVIDER, &from, &to).unwrap();

        assert_eq!(
            load_credential(&dir, &id(PROVIDER, PERSONAL)).unwrap(),
            None
        );
        assert_eq!(
            load_credential(&dir, &id(PROVIDER, TEAM)).unwrap(),
            Some(credential)
        );
    }

    #[test_case(PERSONAL, WORK ; "existing_target")]
    #[test_case(PERSONAL, PERSONAL ; "same_name")]
    fn rename_refuses_an_existing_target(from: &str, to: &str) {
        let (_temp, dir) = state();
        save_credential(&dir, &id(PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        save_credential(&dir, &id(PROVIDER, WORK), &api_key(CREATED_AT)).unwrap();

        let result = rename_credential(
            &dir,
            PROVIDER,
            &CredentialName::new(from).unwrap(),
            &CredentialName::new(to).unwrap(),
        );

        assert!(
            matches!(&result, Err(StorageError::CredentialExists(target)) if *target == id(PROVIDER, to).to_string()),
            "{result:?}"
        );
        assert_eq!(
            load_credential(&dir, &id(PROVIDER, PERSONAL)).unwrap(),
            Some(oauth(CREATED_AT)),
            "{TARGET_KEPT}"
        );
        assert_eq!(
            load_credential(&dir, &id(PROVIDER, WORK)).unwrap(),
            Some(api_key(CREATED_AT)),
            "{TARGET_KEPT}"
        );
    }

    #[test]
    fn rename_of_a_missing_credential_is_not_found() {
        let (_temp, dir) = state();
        assert!(matches!(
            rename_credential(
                &dir,
                PROVIDER,
                &CredentialName::new(PERSONAL).unwrap(),
                &CredentialName::new(TEAM).unwrap(),
            ),
            Err(StorageError::NotFound(_))
        ));
    }

    #[test]
    fn credentials_list_oldest_first_then_by_name_skipping_unreadable() {
        let (_temp, dir) = state();
        save_credential(&dir, &id(PROVIDER, WORK), &oauth(CREATED_AT)).unwrap();
        save_credential(&dir, &id(PROVIDER, TEAM), &api_key(CREATED_AT + 1)).unwrap();
        save_credential(&dir, &id(PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        let broken = id(PROVIDER, "broken");
        save_credential(&dir, &broken, &oauth(CREATED_AT)).unwrap();
        save_auth(
            &record_path(&dir, &broken),
            &json!({"version": RECORD_VERSION}),
        )
        .unwrap();

        let names: Vec<String> = list_credentials(&dir, PROVIDER)
            .unwrap()
            .into_iter()
            .map(|(name, _)| name.to_string())
            .collect();

        assert_eq!(names, [PERSONAL, WORK, TEAM], "{LIST_ORDER}");
        assert!(list_credentials(&dir, OTHER_PROVIDER).unwrap().is_empty());
    }

    #[test]
    fn providers_list_only_those_with_credentials() {
        let (_temp, dir) = state();
        save_credential(&dir, &id(OTHER_PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        save_credential(&dir, &id(PROVIDER, PERSONAL), &oauth(CREATED_AT)).unwrap();
        let removed = id("mistral", PERSONAL);
        save_credential(&dir, &removed, &api_key(CREATED_AT)).unwrap();
        delete_credential(&dir, &removed).unwrap();

        assert_eq!(
            list_credential_providers(&dir).unwrap(),
            [PROVIDER, OTHER_PROVIDER]
        );
    }
}
