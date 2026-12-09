//! Moves older credential layouts into the current one: `auth/accounts/`,
//! where credentials lived while they were called accounts, and before it the
//! one `auth/<provider>.json` per provider, which becomes each provider's
//! `default` credential.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Instant, UNIX_EPOCH};

use tracing::{info, warn};

use super::store::{
    EDITS_LOCK_WAIT, LOCK_EXTENSION, RECORD_EXTENSION, credential_exists, credential_file,
    credentials_root, lock_credential, record_exists, write_credential_locked,
};
use super::{
    AccountIdentity, CredentialId, CredentialName, DEFAULT_CREDENTIAL, StoredCredential,
    StoredSecret, validate_provider_slug,
};
use crate::auth::{
    AUTH_DIR, AUTH_FILE_MODE, ProviderAuth, now_millis, try_load_provider_auth_path,
};
use crate::{
    StateDir, StorageError, exclusive_state_lock, lock_until, sync_parent_dir,
    try_exclusive_lock_in_place,
};

const MCP_PREFIX: &str = "mcp-";
/// Where the store lived while credentials were called accounts.
const ACCOUNTS_DIR: &str = "accounts";
/// In `auth/`, beside both stores, so a move holds no handle inside the
/// directory it renames, which Windows refuses.
const MOVE_LOCK: &str = "credentials-move.lock";

/// Persistent roots this process already migrated.
static MIGRATED_ROOTS: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// What [`migrate_accounts_dir`] did with `auth/accounts/`.
#[derive(Debug, PartialEq, Eq)]
enum AccountsMove {
    Absent,
    Moved,
    /// Records left in `auth/accounts/`: those `auth/credentials/` already
    /// holds under the same name, and any whose name is not a credential's.
    Kept(Vec<PathBuf>),
}

/// Runs [`migrate_accounts_dir`], then [`migrate_legacy_auth`], once per
/// persistent root for the life of the process. A caller that arrives while
/// another migrates waits for it, so nobody reads credentials from a
/// half-moved layout. A failure is logged, the old files stay where they
/// were, and the next process tries again. When `auth/accounts/` could not
/// move, the one-per-provider files wait too, and the line returned tells the
/// user.
pub fn ensure_legacy_auth_migrated(dir: &StateDir) -> Option<String> {
    let mut migrated_roots = MIGRATED_ROOTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !migrated_roots.insert(dir.persistent_path().to_path_buf()) {
        return None;
    }
    let root = dir.persistent_path().display();
    let (old, new) = (accounts_root(dir), credentials_root(dir));
    match migrate_accounts_dir(dir) {
        Ok(AccountsMove::Absent) => {}
        Ok(AccountsMove::Moved) => info!(%root, "moved auth/accounts to auth/credentials"),
        Ok(AccountsMove::Kept(records)) => warn!(
            old = %old.display(),
            new = %new.display(),
            ?records,
            "left the old credentials that the new directory already holds by name; Caudra \
             reads only the new directory"
        ),
        Err(error) => {
            warn!(
                %error,
                old = %old.display(),
                new = %new.display(),
                "could not move auth/accounts to auth/credentials"
            );
            return Some(format!(
                "could not move {} to {} ({error}); Caudra tries again on its next start",
                old.display(),
                new.display()
            ));
        }
    }
    match migrate_legacy_auth(dir) {
        Ok(providers) if providers.is_empty() => {}
        Ok(providers) => {
            info!(
                ?providers,
                "moved the one-per-provider credentials to each provider's default credential"
            );
        }
        Err(error) => warn!(
            %error,
            %root,
            "could not move the one-per-provider credentials to named credentials; \
             sign in again if a provider reports no credential"
        ),
    }
    None
}

fn accounts_root(dir: &StateDir) -> PathBuf {
    dir.persistent_path().join(AUTH_DIR).join(ACCOUNTS_DIR)
}

/// Moves `auth/accounts/` to `auth/credentials/`: one rename while only the
/// old directory exists, which renames a symlink itself rather than its
/// target. With both present, each record the new store lacks moves into it,
/// and the old directory goes once it holds no record.
fn migrate_accounts_dir(dir: &StateDir) -> Result<AccountsMove, StorageError> {
    let old = accounts_root(dir);
    if !record_exists(&old)? {
        return Ok(AccountsMove::Absent);
    }
    let lock_path = dir.persistent_path().join(AUTH_DIR).join(MOVE_LOCK);
    let _lock = lock_until(Instant::now() + EDITS_LOCK_WAIT, || {
        try_exclusive_lock_in_place(&lock_path, AUTH_FILE_MODE)
    })?
    .ok_or(StorageError::CredentialsBusy)?;
    if !record_exists(&old)? {
        return Ok(AccountsMove::Absent);
    }
    let new = credentials_root(dir);
    if !record_exists(&new)? {
        fs::rename(&old, &new)?;
        sync_parent_dir(&new);
        return Ok(AccountsMove::Moved);
    }
    let kept = merge_records(dir, &old)?;
    if !kept.is_empty() {
        return Ok(AccountsMove::Kept(kept));
    }
    fs::remove_dir_all(&old)?;
    sync_parent_dir(&old);
    Ok(AccountsMove::Moved)
}

/// Moves each `<provider>/<name>.json` under `old` that the store lacks into
/// it, under that credential's lock, and removes the old locks beside it.
/// Returns the records it left.
fn merge_records(dir: &StateDir, old: &Path) -> Result<Vec<PathBuf>, StorageError> {
    let mut kept = Vec::new();
    for provider in fs::read_dir(old)? {
        let provider = provider?;
        let Some(slug) = provider.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !provider.file_type()?.is_dir() || validate_provider_slug(&slug).is_err() {
            continue;
        }
        for file in fs::read_dir(provider.path())? {
            let path = file?.path();
            let extension = path.extension().and_then(OsStr::to_str);
            let name = path.file_stem().and_then(OsStr::to_str);
            match (extension, name) {
                (Some(RECORD_EXTENSION), Some(name)) => {
                    let Ok(name) = CredentialName::new(name) else {
                        kept.push(path);
                        continue;
                    };
                    let id = CredentialId::new(&slug, name);
                    let _credential_lock = lock_credential(dir, &id)?;
                    if credential_exists(dir, &id)? {
                        kept.push(path);
                    } else {
                        let moved = credential_file(dir, &id, RECORD_EXTENSION)?;
                        fs::rename(&path, &moved)?;
                        sync_parent_dir(&moved);
                    }
                }
                (Some(LOCK_EXTENSION), _) => fs::remove_file(&path)?,
                _ => {}
            }
        }
    }
    Ok(kept)
}

/// Moves every provider credential file to `auth/credentials/<provider>/default.json`
/// and returns the providers moved. MCP credentials and anything that does not
/// read as a provider credential stay where they are. Safe to rerun, including
/// after a crash between writing the new file and removing the old one: an
/// existing `default` credential is kept and only the old file goes.
pub fn migrate_legacy_auth(dir: &StateDir) -> Result<Vec<String>, StorageError> {
    let auth_dir = dir.persistent_path().join(AUTH_DIR);
    let mut migrated = Vec::new();
    for provider in legacy_providers(&auth_dir)? {
        if migrate_provider(dir, &auth_dir, &provider)? {
            migrated.push(provider);
        }
    }
    Ok(migrated)
}

fn legacy_providers(auth_dir: &Path) -> Result<Vec<String>, StorageError> {
    let entries = match fs::read_dir(auth_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut providers = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || path.extension() != Some(OsStr::new(RECORD_EXTENSION)) {
            continue;
        }
        let Some(provider) = path.file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        if !provider.starts_with(MCP_PREFIX) && validate_provider_slug(provider).is_ok() {
            providers.push(provider.to_owned());
        }
    }
    providers.sort();
    Ok(providers)
}

fn migrate_provider(dir: &StateDir, auth_dir: &Path, provider: &str) -> Result<bool, StorageError> {
    let legacy = auth_dir.join(format!("{provider}.{RECORD_EXTENSION}"));
    let legacy_lock_path = auth_dir.join(format!("{provider}.{LOCK_EXTENSION}"));
    let legacy_lock = exclusive_state_lock(&legacy_lock_path, AUTH_FILE_MODE)?;
    let secret = match try_load_provider_auth_path(&legacy) {
        Ok(Some(ProviderAuth::OAuth(tokens))) => StoredSecret::OAuth(tokens),
        Ok(Some(ProviderAuth::ApiKey(credentials))) => StoredSecret::ApiKey(credentials),
        Ok(None) => return Ok(false),
        Err(error) => {
            warn!(
                path = %legacy.display(),
                %error,
                "leaving an auth file that does not read as a provider credential"
            );
            return Ok(false);
        }
    };
    let id = CredentialId::new(provider, CredentialName::new(DEFAULT_CREDENTIAL)?);
    {
        let _credential_lock = lock_credential(dir, &id)?;
        if !credential_exists(dir, &id)? {
            let credential = StoredCredential {
                secret,
                identity: AccountIdentity::default(),
                created_at: modified_millis(&legacy),
            };
            write_credential_locked(dir, &id, &credential)?;
        }
    }
    fs::remove_file(&legacy)?;
    drop(legacy_lock);
    match fs::remove_file(&legacy_lock_path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(true),
    }
}

/// When the old file was last written, which is the closest record of when
/// the credential was added.
fn modified_millis(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or_else(now_millis, |elapsed| elapsed.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::auth::{OAuthTokens, ProviderCredentials, save_auth};
    use crate::credentials::{list_credentials, load_credential, save_credential};

    const ANTHROPIC: &str = "anthropic";
    const OPENAI: &str = "openai";
    const MCP_FILE: &str = "mcp-server";
    const NOT_A_CREDENTIAL: &str = "notes";
    const ACCESS: &str = "access-token";
    const REFRESH: &str = "refresh-token";
    const EXPIRES: u64 = 9_999_999_999_999;
    const OPENAI_ACCOUNT: &str = "acct_123";
    const API_KEY: &str = "sk-test-key";
    const NEWER_KEY: &str = "sk-newer-key";
    const MODIFIED_MS: u64 = 1_767_225_600_000;
    const MOVED: &str = "a provider credential must become the provider's default credential";
    const OLD_REMOVED: &str = "a migrated provider must leave no old file or lock behind";
    const UNTOUCHED: &str = "files that are not provider credentials must stay where they are";
    const IDEMPOTENT: &str = "a second run must find nothing left to move";
    const NEW_KEPT: &str = "an existing default credential must win over the leftover old file";
    const ONCE: &str = "the process-wide wrapper must migrate a root only once";
    const DIR_MOVED: &str = "auth/accounts must become auth/credentials with what it holds";
    const BOTH_KEPT: &str =
        "a name both directories hold must keep the new record and leave the old file";
    const MERGED: &str = "a record only the old directory holds must join the new one";
    #[cfg(unix)]
    const LINK_MOVED: &str = "a symlinked auth/accounts must move as the link, not its target";
    const FAILED_KEPT: &str = "a failed move must leave the old store and skip the legacy files";
    #[cfg(unix)]
    const LINK_TARGET: &str = "elsewhere";

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, dir)
    }

    fn legacy_path(dir: &StateDir, stem: &str, extension: &str) -> PathBuf {
        dir.persistent_path()
            .join(AUTH_DIR)
            .join(format!("{stem}.{extension}"))
    }

    fn write_legacy(dir: &StateDir, stem: &str, value: &serde_json::Value) -> PathBuf {
        let path = legacy_path(dir, stem, RECORD_EXTENSION);
        save_auth(&path, value).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_millis(MODIFIED_MS))
            .unwrap();
        exclusive_state_lock(&legacy_path(dir, stem, LOCK_EXTENSION), AUTH_FILE_MODE).unwrap();
        path
    }

    fn accounts_dir(dir: &StateDir) -> PathBuf {
        dir.persistent_path().join(AUTH_DIR).join(ACCOUNTS_DIR)
    }

    /// A store as a build from before the rename left it, holding each
    /// provider's `default` credential.
    fn write_accounts_dir(dir: &StateDir, providers: &[&str]) -> StoredCredential {
        let credential = api_key_credential(API_KEY, MODIFIED_MS);
        for provider in providers {
            save_credential(dir, &default_id(provider), &credential).unwrap();
        }
        fs::rename(credentials_root(dir), accounts_dir(dir)).unwrap();
        credential
    }

    fn api_key_credential(key: &str, created_at: u64) -> StoredCredential {
        StoredCredential {
            secret: StoredSecret::ApiKey(credentials(key)),
            identity: AccountIdentity::default(),
            created_at,
        }
    }

    fn default_id(provider: &str) -> CredentialId {
        CredentialId::new(provider, CredentialName::new(DEFAULT_CREDENTIAL).unwrap())
    }

    fn oauth_tokens() -> OAuthTokens {
        OAuthTokens {
            access: ACCESS.into(),
            refresh: REFRESH.into(),
            expires: EXPIRES,
            account_id: Some(OPENAI_ACCOUNT.into()),
        }
    }

    fn credentials(api_key: &str) -> ProviderCredentials {
        ProviderCredentials {
            api_key: api_key.into(),
            host: None,
            origin: None,
        }
    }

    #[test_case(
        json!(oauth_tokens()),
        StoredSecret::OAuth(oauth_tokens())
        ; "oauth"
    )]
    #[test_case(
        json!(credentials(API_KEY)),
        StoredSecret::ApiKey(credentials(API_KEY))
        ; "api_key"
    )]
    fn provider_files_become_default_credentials(legacy: serde_json::Value, secret: StoredSecret) {
        let (_temp, dir) = state();
        write_legacy(&dir, OPENAI, &legacy);

        assert_eq!(migrate_legacy_auth(&dir).unwrap(), [OPENAI], "{MOVED}");

        assert_eq!(
            load_credential(&dir, &default_id(OPENAI)).unwrap(),
            Some(StoredCredential {
                secret,
                identity: AccountIdentity::default(),
                created_at: MODIFIED_MS,
            }),
            "{MOVED}"
        );
        for extension in [RECORD_EXTENSION, LOCK_EXTENSION] {
            assert!(
                !legacy_path(&dir, OPENAI, extension).exists(),
                "{OLD_REMOVED}"
            );
        }
    }

    #[test]
    fn other_auth_files_are_left_alone() {
        let (_temp, dir) = state();
        let mcp = write_legacy(&dir, MCP_FILE, &json!(oauth_tokens()));
        let notes = write_legacy(&dir, NOT_A_CREDENTIAL, &json!({"remember": true}));

        assert!(migrate_legacy_auth(&dir).unwrap().is_empty(), "{UNTOUCHED}");

        assert!(mcp.is_file(), "{UNTOUCHED}");
        assert!(notes.is_file(), "{UNTOUCHED}");
        assert!(
            list_credentials(&dir, MCP_FILE).unwrap().is_empty(),
            "{UNTOUCHED}"
        );
    }

    #[test]
    fn a_second_run_moves_nothing() {
        let (_temp, dir) = state();
        write_legacy(&dir, ANTHROPIC, &json!(oauth_tokens()));
        migrate_legacy_auth(&dir).unwrap();
        let migrated = load_credential(&dir, &default_id(ANTHROPIC)).unwrap();

        assert!(
            migrate_legacy_auth(&dir).unwrap().is_empty(),
            "{IDEMPOTENT}"
        );
        assert_eq!(
            load_credential(&dir, &default_id(ANTHROPIC)).unwrap(),
            migrated,
            "{IDEMPOTENT}"
        );
    }

    #[test]
    fn a_crash_after_writing_keeps_the_new_credential_and_removes_the_old_file() {
        let (_temp, dir) = state();
        let existing = StoredCredential {
            secret: StoredSecret::ApiKey(credentials(NEWER_KEY)),
            identity: AccountIdentity::default(),
            created_at: MODIFIED_MS + 1,
        };
        save_credential(&dir, &default_id(ANTHROPIC), &existing).unwrap();
        let legacy = write_legacy(&dir, ANTHROPIC, &json!(credentials(API_KEY)));

        assert_eq!(migrate_legacy_auth(&dir).unwrap(), [ANTHROPIC]);

        assert_eq!(
            load_credential(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(existing),
            "{NEW_KEPT}"
        );
        assert!(!legacy.exists(), "{OLD_REMOVED}");
    }

    #[test]
    fn the_wrapper_migrates_each_root_once() {
        let (_temp, dir) = state();
        write_legacy(&dir, ANTHROPIC, &json!(oauth_tokens()));
        ensure_legacy_auth_migrated(&dir);
        let late = write_legacy(&dir, OPENAI, &json!(credentials(API_KEY)));

        ensure_legacy_auth_migrated(&dir);

        assert!(
            load_credential(&dir, &default_id(ANTHROPIC))
                .unwrap()
                .is_some(),
            "{MOVED}"
        );
        assert!(late.is_file(), "{ONCE}");
    }

    #[test]
    fn the_accounts_directory_moves_once() {
        let (_temp, dir) = state();
        let credential = write_accounts_dir(&dir, &[ANTHROPIC]);

        assert_eq!(
            migrate_accounts_dir(&dir).unwrap(),
            AccountsMove::Moved,
            "{DIR_MOVED}"
        );

        assert!(!accounts_dir(&dir).exists(), "{DIR_MOVED}");
        assert_eq!(
            load_credential(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(credential),
            "{DIR_MOVED}"
        );
        assert_eq!(
            migrate_accounts_dir(&dir).unwrap(),
            AccountsMove::Absent,
            "{IDEMPOTENT}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_accounts_directory_moves_as_the_link() {
        let (temp, dir) = state();
        let credential = write_accounts_dir(&dir, &[ANTHROPIC]);
        let target = temp.path().join(LINK_TARGET);
        fs::rename(accounts_dir(&dir), &target).unwrap();
        std::os::unix::fs::symlink(&target, accounts_dir(&dir)).unwrap();

        assert_eq!(
            migrate_accounts_dir(&dir).unwrap(),
            AccountsMove::Moved,
            "{DIR_MOVED}"
        );

        assert!(!accounts_dir(&dir).exists(), "{DIR_MOVED}");
        assert!(
            fs::symlink_metadata(credentials_root(&dir))
                .unwrap()
                .file_type()
                .is_symlink(),
            "{LINK_MOVED}"
        );
        assert!(target.join(ANTHROPIC).is_dir(), "{LINK_MOVED}");
        assert_eq!(
            load_credential(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(credential),
            "{LINK_MOVED}"
        );
    }

    #[test]
    fn records_join_an_existing_credentials_directory() {
        let (_temp, dir) = state();
        let moved = write_accounts_dir(&dir, &[ANTHROPIC]);
        let kept = api_key_credential(NEWER_KEY, MODIFIED_MS + 1);
        save_credential(&dir, &default_id(OPENAI), &kept).unwrap();

        assert_eq!(
            migrate_accounts_dir(&dir).unwrap(),
            AccountsMove::Moved,
            "{MERGED}"
        );

        assert!(!accounts_dir(&dir).exists(), "{MERGED}");
        assert_eq!(
            load_credential(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(moved),
            "{MERGED}"
        );
        assert_eq!(
            load_credential(&dir, &default_id(OPENAI)).unwrap(),
            Some(kept),
            "{MERGED}"
        );
        assert_eq!(
            migrate_accounts_dir(&dir).unwrap(),
            AccountsMove::Absent,
            "{IDEMPOTENT}"
        );
    }

    #[test]
    fn a_name_both_directories_hold_keeps_the_new_record_and_the_old_file() {
        let (_temp, dir) = state();
        let moved = write_accounts_dir(&dir, &[ANTHROPIC, OPENAI]);
        let newer = api_key_credential(NEWER_KEY, MODIFIED_MS + 1);
        save_credential(&dir, &default_id(ANTHROPIC), &newer).unwrap();
        let old_record = accounts_dir(&dir)
            .join(ANTHROPIC)
            .join(format!("{DEFAULT_CREDENTIAL}.{RECORD_EXTENSION}"));
        let kept = AccountsMove::Kept(vec![old_record.clone()]);

        assert_eq!(migrate_accounts_dir(&dir).unwrap(), kept, "{BOTH_KEPT}");

        assert!(old_record.is_file(), "{BOTH_KEPT}");
        assert!(
            !old_record.with_extension(LOCK_EXTENSION).exists(),
            "{OLD_REMOVED}"
        );
        assert_eq!(
            load_credential(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(newer),
            "{BOTH_KEPT}"
        );
        assert_eq!(
            load_credential(&dir, &default_id(OPENAI)).unwrap(),
            Some(moved),
            "{MERGED}"
        );
        assert_eq!(migrate_accounts_dir(&dir).unwrap(), kept, "{IDEMPOTENT}");
    }

    #[test]
    fn a_failed_move_leaves_the_old_store_and_the_legacy_files() {
        let (_temp, dir) = state();
        let credential = write_accounts_dir(&dir, &[ANTHROPIC]);
        fs::write(credentials_root(&dir), NOT_A_CREDENTIAL).unwrap();
        let legacy = write_legacy(&dir, OPENAI, &json!(credentials(API_KEY)));

        assert!(ensure_legacy_auth_migrated(&dir).is_some(), "{FAILED_KEPT}");

        assert!(legacy.is_file(), "{FAILED_KEPT}");
        fs::remove_file(credentials_root(&dir)).unwrap();
        fs::rename(accounts_dir(&dir), credentials_root(&dir)).unwrap();
        assert_eq!(
            load_credential(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(credential),
            "{FAILED_KEPT}"
        );
    }

    #[test]
    fn a_missing_accounts_directory_moves_nothing() {
        let (_temp, dir) = state();

        assert_eq!(
            migrate_accounts_dir(&dir).unwrap(),
            AccountsMove::Absent,
            "{IDEMPOTENT}"
        );
        assert!(!credentials_root(&dir).exists(), "{IDEMPOTENT}");
    }
}
