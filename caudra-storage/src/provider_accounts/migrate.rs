//! Moves older provider account layouts into the current one: `auth/credentials/`,
//! where development builds kept provider accounts while they were called
//! credentials, and before it the one `auth/<provider>.json` per provider,
//! which becomes each provider's `default` account.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Instant, UNIX_EPOCH};

use tracing::{info, warn};

use super::store::{
    EDITS_LOCK_WAIT, LOCK_EXTENSION, RECORD_EXTENSION, lock_provider_account,
    provider_account_exists, provider_account_file, provider_accounts_root, read_provider_account,
    record_exists, write_provider_account_locked,
};
use super::{
    AccountIdentity, DEFAULT_PROVIDER_ACCOUNT, ProviderAccountId, ProviderAccountName,
    StoredProviderAccount, StoredSecret, validate_provider_slug,
};
use crate::auth::{
    AUTH_DIR, AUTH_FILE_MODE, ProviderAuth, now_millis, try_load_provider_auth_path,
};
use crate::{
    StateDir, StorageError, exclusive_state_lock, lock_until, sync_parent_dir,
    try_exclusive_lock_in_place,
};

const MCP_PREFIX: &str = "mcp-";
/// Where development builds kept the store while provider accounts were
/// called credentials.
const CREDENTIALS_DIR: &str = "credentials";
/// In `auth/`, beside both stores, so a move holds no handle inside the
/// directory it renames, which Windows refuses.
const MOVE_LOCK: &str = "accounts-move.lock";

/// Persistent roots this process already migrated.
static MIGRATED_ROOTS: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// What [`migrate_credentials_dir`] did with `auth/credentials/`.
#[derive(Debug, PartialEq, Eq)]
enum CredentialsMove {
    Absent,
    Moved,
    /// Both names reach one directory, or one holds the other, so there is
    /// nothing to move and nothing may be removed.
    Overlapping,
    /// Entries left in `auth/credentials/`: records no account may take, and
    /// anything that is not a provider account record.
    Kept(Vec<PathBuf>),
}

/// Runs [`migrate_credentials_dir`], then [`migrate_legacy_auth`], once per
/// persistent root for the life of the process. A caller that arrives while
/// another migrates waits for it, so nobody reads provider accounts from a
/// half-moved layout. A failure is logged, the old files stay where they
/// were, and the next process tries again. When `auth/credentials/` could not
/// move, the line returned tells the user; the one-per-provider files still
/// move, since a later merge puts the newer `auth/credentials/` record over
/// any `default` account they became.
pub fn ensure_legacy_auth_migrated(dir: &StateDir) -> Option<String> {
    let mut migrated_roots = MIGRATED_ROOTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !migrated_roots.insert(dir.persistent_path().to_path_buf()) {
        return None;
    }
    let root = dir.persistent_path().display();
    let (old, new) = (credentials_root(dir), provider_accounts_root(dir));
    let failure = match migrate_credentials_dir(dir) {
        Ok(CredentialsMove::Absent) => None,
        Ok(CredentialsMove::Moved) => {
            info!(%root, "moved auth/credentials to auth/accounts");
            None
        }
        Ok(CredentialsMove::Overlapping) => {
            warn!(
                old = %old.display(),
                new = %new.display(),
                "auth/credentials and auth/accounts are one directory or one holds the other; \
                 left both as they are"
            );
            None
        }
        Ok(CredentialsMove::Kept(entries)) => {
            warn!(
                old = %old.display(),
                new = %new.display(),
                ?entries,
                "left the old entries that are not provider accounts Caudra can move; Caudra \
                 reads only the new directory"
            );
            None
        }
        Err(error) => {
            warn!(
                %error,
                old = %old.display(),
                new = %new.display(),
                "could not move auth/credentials to auth/accounts"
            );
            Some(format!(
                "could not move {} to {} ({error}); Caudra tries again on its next start",
                old.display(),
                new.display()
            ))
        }
    };
    match migrate_legacy_auth(dir) {
        Ok(providers) if providers.is_empty() => {}
        Ok(providers) => {
            info!(
                ?providers,
                "moved single-account credentials to each provider's default account"
            );
        }
        Err(error) => warn!(
            %error,
            %root,
            "could not move single-account credentials to named accounts; sign in again if a \
             provider reports no credential"
        ),
    }
    failure
}

fn credentials_root(dir: &StateDir) -> PathBuf {
    dir.persistent_path().join(AUTH_DIR).join(CREDENTIALS_DIR)
}

/// Moves `auth/credentials/` to `auth/accounts/`: one rename while only the
/// old directory exists, which renames a symlink itself rather than its
/// target. With both present, each old record replaces the one of its name
/// in the store, which an earlier move could have left stale, and the old
/// directory goes once it holds no record.
fn migrate_credentials_dir(dir: &StateDir) -> Result<CredentialsMove, StorageError> {
    let old = credentials_root(dir);
    if !record_exists(&old)? {
        return Ok(CredentialsMove::Absent);
    }
    let lock_path = dir.persistent_path().join(AUTH_DIR).join(MOVE_LOCK);
    let _lock = lock_until(Instant::now() + EDITS_LOCK_WAIT, || {
        try_exclusive_lock_in_place(&lock_path, AUTH_FILE_MODE)
    })?
    .ok_or(StorageError::ProviderAccountsBusy)?;
    if !record_exists(&old)? {
        return Ok(CredentialsMove::Absent);
    }
    let new = provider_accounts_root(dir);
    if !record_exists(&new)? {
        fs::rename(&old, &new)?;
        sync_parent_dir(&new);
        return Ok(CredentialsMove::Moved);
    }
    if overlapping(&old, &new)? {
        return Ok(CredentialsMove::Overlapping);
    }
    let kept = merge_records(dir, &old)?;
    if !kept.is_empty() {
        return Ok(CredentialsMove::Kept(kept));
    }
    if fs::symlink_metadata(&old)?.file_type().is_symlink() {
        fs::remove_file(&old)?;
    } else {
        fs::remove_dir(&old)?;
    }
    sync_parent_dir(&old);
    Ok(CredentialsMove::Moved)
}

/// Whether both paths reach one directory, or one holds the other, through
/// symlinks or a bind mount: a merge would then move records onto
/// themselves before removing the store they live in.
fn overlapping(old: &Path, new: &Path) -> Result<bool, StorageError> {
    let (old, new) = (fs::canonicalize(old)?, fs::canonicalize(new)?);
    Ok(old.starts_with(&new) || new.starts_with(&old) || same_directory(&old, &new)?)
}

#[cfg(unix)]
fn same_directory(left: &Path, right: &Path) -> Result<bool, StorageError> {
    use std::os::unix::fs::MetadataExt;
    let (left, right) = (fs::metadata(left)?, fs::metadata(right)?);
    Ok(left.dev() == right.dev() && left.ino() == right.ino())
}

#[cfg(not(unix))]
fn same_directory(_left: &Path, _right: &Path) -> Result<bool, StorageError> {
    Ok(false)
}

/// Moves each `<provider>/<name>.json` under `old` into the store, under that
/// account's lock and over any record of the same name, removes the old
/// locks beside it, and removes each provider directory it emptied. Returns
/// every entry it left: records no account may take or no copy could read,
/// and anything that is not a record, a lock, or a provider directory.
fn merge_records(dir: &StateDir, old: &Path) -> Result<Vec<PathBuf>, StorageError> {
    let mut kept = Vec::new();
    for provider in fs::read_dir(old)? {
        let provider = provider?;
        let slug = provider.file_name().into_string().ok();
        let Some(slug) = slug.filter(|slug| {
            validate_provider_slug(slug).is_ok()
                && provider.file_type().is_ok_and(|kind| kind.is_dir())
        }) else {
            kept.push(provider.path());
            continue;
        };
        let kept_before = kept.len();
        for file in fs::read_dir(provider.path())? {
            let path = file?.path();
            let extension = path.extension().and_then(OsStr::to_str);
            let name = path
                .file_stem()
                .and_then(OsStr::to_str)
                .and_then(|name| ProviderAccountName::new(name).ok());
            match (extension, name) {
                (Some(RECORD_EXTENSION), Some(name)) => {
                    let id = ProviderAccountId::new(&slug, name);
                    if !move_record(dir, &id, &path)? {
                        kept.push(path);
                    }
                }
                (Some(LOCK_EXTENSION), _) if path.is_file() => fs::remove_file(&path)?,
                _ => kept.push(path),
            }
        }
        if kept.len() == kept_before {
            fs::remove_dir(provider.path())?;
        }
    }
    Ok(kept)
}

/// Renames one old record over the store's, or, when the old directory
/// lives on another filesystem, rewrites it into the store and removes the
/// original. Returns false for a record left in place because it does not
/// read as one.
fn move_record(dir: &StateDir, id: &ProviderAccountId, path: &Path) -> Result<bool, StorageError> {
    let _provider_account_lock = lock_provider_account(dir, id)?;
    let moved = provider_account_file(dir, id, RECORD_EXTENSION)?;
    match fs::rename(path, &moved) {
        Ok(()) => {
            sync_parent_dir(&moved);
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::CrossesDevices => {
            copy_record_locked(dir, id, path)
        }
        Err(error) => Err(error.into()),
    }
}

/// For a caller holding the account's lock.
fn copy_record_locked(
    dir: &StateDir,
    id: &ProviderAccountId,
    path: &Path,
) -> Result<bool, StorageError> {
    let record = match read_provider_account(path) {
        Ok(Some(record)) => record,
        Ok(None) => return Ok(true),
        Err(error) => {
            warn!(path = %path.display(), %error, "leaving an old record that does not read");
            return Ok(false);
        }
    };
    write_provider_account_locked(dir, id, &record)?;
    fs::remove_file(path)?;
    sync_parent_dir(path);
    Ok(true)
}

/// Moves every provider credential file to `auth/accounts/<provider>/default.json`
/// and returns the providers moved. MCP credentials and anything that does not
/// read as a provider credential stay where they are. Safe to rerun, including
/// after a crash between writing the new file and removing the old one: an
/// existing `default` account is kept and only the old file goes.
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
    let id = ProviderAccountId::new(
        provider,
        ProviderAccountName::new(DEFAULT_PROVIDER_ACCOUNT)?,
    );
    {
        let _provider_account_lock = lock_provider_account(dir, &id)?;
        if !provider_account_exists(dir, &id)? {
            let provider_account = StoredProviderAccount {
                secret,
                identity: AccountIdentity::default(),
                created_at: modified_millis(&legacy),
            };
            write_provider_account_locked(dir, &id, &provider_account)?;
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
/// the account was added.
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
    use crate::provider_accounts::{
        list_provider_accounts, load_provider_account, save_provider_account,
    };

    const ANTHROPIC: &str = "anthropic";
    const OPENAI: &str = "openai";
    const MCP_FILE: &str = "mcp-server";
    const NOT_A_PROVIDER_ACCOUNT: &str = "notes";
    const UNNAMEABLE: &str = "Not A Name";
    const ACCESS: &str = "access-token";
    const REFRESH: &str = "refresh-token";
    const EXPIRES: u64 = 9_999_999_999_999;
    const OPENAI_ACCOUNT: &str = "acct_123";
    const API_KEY: &str = "sk-test-key";
    const NEWER_KEY: &str = "sk-newer-key";
    const STALE_KEY: &str = "sk-stale-key";
    const MODIFIED_MS: u64 = 1_767_225_600_000;
    const MOVED: &str = "a provider credential file must become the provider's default account";
    const OLD_REMOVED: &str = "a migrated provider must leave no old file or lock behind";
    const UNTOUCHED: &str = "files that are not provider credentials must stay where they are";
    const IDEMPOTENT: &str = "a second run must find nothing left to move";
    const NEW_KEPT: &str = "an existing default account must win over the leftover old file";
    const ONCE: &str = "the process-wide wrapper must migrate a root only once";
    const DIR_MOVED: &str = "auth/credentials must become auth/accounts with what it holds";
    const OLD_WINS: &str =
        "a record from auth/credentials must replace the stale one auth/accounts holds";
    const MERGED: &str = "a record only one directory holds must end up in auth/accounts";
    const UNNAMEABLE_KEPT: &str = "a record no account may take must stay with the old directory";
    #[cfg(unix)]
    const LINK_MOVED: &str = "a symlinked auth/credentials must move as the link, not its target";
    const FAILED_KEPT: &str = "a failed move must leave the old store and report it";
    #[cfg(unix)]
    const OVERLAP_KEPT: &str =
        "directories that reach one another must both stay with every record";
    const UNKNOWN_KEPT: &str = "every entry that is not a record must stay with the old directory";
    const COPIED: &str = "a copied record must land in the store and leave the old directory";
    const UNREADABLE_KEPT: &str = "a record that does not read must stay where it is";
    const NOTES_FILE: &str = "notes.txt";
    const RECORD_COPY: &str = "copied.json";
    const ACCOUNTS_UNTOUCHED: &str = "auth/accounts alone must stay as it is";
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

    /// A store as a build from the credentials rename left it, holding each
    /// provider's `default` account.
    fn write_credentials_dir(dir: &StateDir, providers: &[&str]) -> StoredProviderAccount {
        let provider_account = api_key_account(API_KEY, MODIFIED_MS);
        for provider in providers {
            save_provider_account(dir, &default_id(provider), &provider_account).unwrap();
        }
        fs::rename(provider_accounts_root(dir), credentials_root(dir)).unwrap();
        provider_account
    }

    fn api_key_account(key: &str, created_at: u64) -> StoredProviderAccount {
        StoredProviderAccount {
            secret: StoredSecret::ApiKey(credentials(key)),
            identity: AccountIdentity::default(),
            created_at,
        }
    }

    fn default_id(provider: &str) -> ProviderAccountId {
        ProviderAccountId::new(
            provider,
            ProviderAccountName::new(DEFAULT_PROVIDER_ACCOUNT).unwrap(),
        )
    }

    fn oauth_tokens() -> OAuthTokens {
        OAuthTokens {
            access: ACCESS.into(),
            refresh: REFRESH.into(),
            expires: EXPIRES,
            refresh_expires: None,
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
    fn provider_files_become_default_accounts(legacy: serde_json::Value, secret: StoredSecret) {
        let (_temp, dir) = state();
        write_legacy(&dir, OPENAI, &legacy);

        assert_eq!(migrate_legacy_auth(&dir).unwrap(), [OPENAI], "{MOVED}");

        assert_eq!(
            load_provider_account(&dir, &default_id(OPENAI)).unwrap(),
            Some(StoredProviderAccount {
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
        let notes = write_legacy(&dir, NOT_A_PROVIDER_ACCOUNT, &json!({"remember": true}));

        assert!(migrate_legacy_auth(&dir).unwrap().is_empty(), "{UNTOUCHED}");

        assert!(mcp.is_file(), "{UNTOUCHED}");
        assert!(notes.is_file(), "{UNTOUCHED}");
        assert!(
            list_provider_accounts(&dir, MCP_FILE).unwrap().is_empty(),
            "{UNTOUCHED}"
        );
    }

    #[test]
    fn a_second_run_moves_nothing() {
        let (_temp, dir) = state();
        write_legacy(&dir, ANTHROPIC, &json!(oauth_tokens()));
        migrate_legacy_auth(&dir).unwrap();
        let migrated = load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap();

        assert!(
            migrate_legacy_auth(&dir).unwrap().is_empty(),
            "{IDEMPOTENT}"
        );
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            migrated,
            "{IDEMPOTENT}"
        );
    }

    #[test]
    fn a_crash_after_writing_keeps_the_new_account_and_removes_the_old_file() {
        let (_temp, dir) = state();
        let existing = api_key_account(NEWER_KEY, MODIFIED_MS + 1);
        save_provider_account(&dir, &default_id(ANTHROPIC), &existing).unwrap();
        let legacy = write_legacy(&dir, ANTHROPIC, &json!(credentials(API_KEY)));

        assert_eq!(migrate_legacy_auth(&dir).unwrap(), [ANTHROPIC]);

        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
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
            load_provider_account(&dir, &default_id(ANTHROPIC))
                .unwrap()
                .is_some(),
            "{MOVED}"
        );
        assert!(late.is_file(), "{ONCE}");
    }

    #[test]
    fn the_credentials_directory_moves_once() {
        let (_temp, dir) = state();
        let provider_account = write_credentials_dir(&dir, &[ANTHROPIC]);

        assert_eq!(
            migrate_credentials_dir(&dir).unwrap(),
            CredentialsMove::Moved,
            "{DIR_MOVED}"
        );

        assert!(!credentials_root(&dir).exists(), "{DIR_MOVED}");
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(provider_account),
            "{DIR_MOVED}"
        );
        assert_eq!(
            migrate_credentials_dir(&dir).unwrap(),
            CredentialsMove::Absent,
            "{IDEMPOTENT}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_credentials_directory_moves_as_the_link() {
        let (temp, dir) = state();
        let provider_account = write_credentials_dir(&dir, &[ANTHROPIC]);
        let target = temp.path().join(LINK_TARGET);
        fs::rename(credentials_root(&dir), &target).unwrap();
        std::os::unix::fs::symlink(&target, credentials_root(&dir)).unwrap();

        assert_eq!(
            migrate_credentials_dir(&dir).unwrap(),
            CredentialsMove::Moved,
            "{DIR_MOVED}"
        );

        assert!(!credentials_root(&dir).exists(), "{DIR_MOVED}");
        assert!(
            fs::symlink_metadata(provider_accounts_root(&dir))
                .unwrap()
                .file_type()
                .is_symlink(),
            "{LINK_MOVED}"
        );
        assert!(target.join(ANTHROPIC).is_dir(), "{LINK_MOVED}");
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(provider_account),
            "{LINK_MOVED}"
        );
    }

    #[test]
    fn records_from_credentials_replace_leftovers_in_accounts() {
        let (_temp, dir) = state();
        let moved = write_credentials_dir(&dir, &[ANTHROPIC]);
        save_provider_account(
            &dir,
            &default_id(ANTHROPIC),
            &api_key_account(STALE_KEY, MODIFIED_MS + 1),
        )
        .unwrap();
        let untouched = api_key_account(NEWER_KEY, MODIFIED_MS + 1);
        save_provider_account(&dir, &default_id(OPENAI), &untouched).unwrap();

        assert_eq!(
            migrate_credentials_dir(&dir).unwrap(),
            CredentialsMove::Moved,
            "{OLD_WINS}"
        );

        assert!(!credentials_root(&dir).exists(), "{OLD_WINS}");
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(moved),
            "{OLD_WINS}"
        );
        assert_eq!(
            load_provider_account(&dir, &default_id(OPENAI)).unwrap(),
            Some(untouched),
            "{MERGED}"
        );
        assert_eq!(
            migrate_credentials_dir(&dir).unwrap(),
            CredentialsMove::Absent,
            "{IDEMPOTENT}"
        );
    }

    #[test]
    fn a_record_no_account_may_take_keeps_the_old_directory() {
        let (_temp, dir) = state();
        let moved = write_credentials_dir(&dir, &[ANTHROPIC]);
        let unnameable = credentials_root(&dir)
            .join(ANTHROPIC)
            .join(format!("{UNNAMEABLE}.{RECORD_EXTENSION}"));
        save_auth(&unnameable, &json!(credentials(API_KEY))).unwrap();
        save_provider_account(
            &dir,
            &default_id(OPENAI),
            &api_key_account(NEWER_KEY, MODIFIED_MS),
        )
        .unwrap();
        let kept = CredentialsMove::Kept(vec![unnameable.clone()]);

        assert_eq!(
            migrate_credentials_dir(&dir).unwrap(),
            kept,
            "{UNNAMEABLE_KEPT}"
        );

        assert!(unnameable.is_file(), "{UNNAMEABLE_KEPT}");
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(moved),
            "{MERGED}"
        );
        assert_eq!(migrate_credentials_dir(&dir).unwrap(), kept, "{IDEMPOTENT}");
    }

    #[cfg(unix)]
    #[test_case(true ; "accounts_links_to_credentials")]
    #[test_case(false ; "credentials_links_to_accounts")]
    fn overlapping_directories_move_nothing(accounts_is_link: bool) {
        let (_temp, dir) = state();
        let provider_account = write_credentials_dir(&dir, &[ANTHROPIC]);
        let (link, target) = if accounts_is_link {
            (provider_accounts_root(&dir), credentials_root(&dir))
        } else {
            fs::rename(credentials_root(&dir), provider_accounts_root(&dir)).unwrap();
            (credentials_root(&dir), provider_accounts_root(&dir))
        };
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert_eq!(
            migrate_credentials_dir(&dir).unwrap(),
            CredentialsMove::Overlapping,
            "{OVERLAP_KEPT}"
        );

        assert!(target.is_dir(), "{OVERLAP_KEPT}");
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(provider_account),
            "{OVERLAP_KEPT}"
        );
    }

    #[test]
    fn entries_that_are_not_records_stay_with_the_old_directory() {
        let (temp, dir) = state();
        let moved = write_credentials_dir(&dir, &[ANTHROPIC]);
        let old = credentials_root(&dir);
        let mut unknown = vec![
            old.join(NOTES_FILE),
            old.join(ANTHROPIC).join(NOTES_FILE),
            old.join(UNNAMEABLE),
        ];
        fs::write(&unknown[0], NOT_A_PROVIDER_ACCOUNT).unwrap();
        fs::write(&unknown[1], NOT_A_PROVIDER_ACCOUNT).unwrap();
        fs::create_dir(&unknown[2]).unwrap();
        fs::write(unknown[2].join(NOTES_FILE), NOT_A_PROVIDER_ACCOUNT).unwrap();
        #[cfg(unix)]
        {
            let target = temp.path().join(LINK_TARGET);
            fs::create_dir(&target).unwrap();
            std::os::unix::fs::symlink(&target, old.join(OPENAI)).unwrap();
            unknown.push(old.join(OPENAI));
        }
        #[cfg(not(unix))]
        let _ = temp;
        save_provider_account(
            &dir,
            &default_id(OPENAI),
            &api_key_account(NEWER_KEY, MODIFIED_MS),
        )
        .unwrap();

        let CredentialsMove::Kept(mut kept) = migrate_credentials_dir(&dir).unwrap() else {
            panic!("{UNKNOWN_KEPT}");
        };

        kept.sort();
        unknown.sort();
        assert_eq!(kept, unknown, "{UNKNOWN_KEPT}");
        for entry in &unknown {
            assert!(fs::symlink_metadata(entry).is_ok(), "{UNKNOWN_KEPT}");
        }
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(moved),
            "{MERGED}"
        );
    }

    #[test]
    fn a_copied_record_lands_in_the_store_and_leaves_the_old_one() {
        let (temp, dir) = state();
        let provider_account = api_key_account(API_KEY, MODIFIED_MS);
        let id = default_id(ANTHROPIC);
        save_provider_account(&dir, &id, &provider_account).unwrap();
        let old = temp.path().join(RECORD_COPY);
        fs::rename(
            provider_account_file(&dir, &id, RECORD_EXTENSION).unwrap(),
            &old,
        )
        .unwrap();

        let _lock = lock_provider_account(&dir, &id).unwrap();
        assert!(copy_record_locked(&dir, &id, &old).unwrap(), "{COPIED}");

        assert!(!old.exists(), "{COPIED}");
        assert_eq!(
            load_provider_account(&dir, &id).unwrap(),
            Some(provider_account),
            "{COPIED}"
        );
    }

    #[test]
    fn a_record_that_does_not_read_is_not_copied() {
        let (temp, dir) = state();
        let id = default_id(ANTHROPIC);
        let old = temp.path().join(RECORD_COPY);
        save_auth(&old, &json!({"remember": true})).unwrap();

        let _lock = lock_provider_account(&dir, &id).unwrap();
        assert!(
            !copy_record_locked(&dir, &id, &old).unwrap(),
            "{UNREADABLE_KEPT}"
        );

        assert!(old.is_file(), "{UNREADABLE_KEPT}");
        assert_eq!(
            load_provider_account(&dir, &id).unwrap(),
            None,
            "{UNREADABLE_KEPT}"
        );
    }

    #[test]
    fn a_failed_move_leaves_the_old_store_and_reports_it() {
        let (_temp, dir) = state();
        let provider_account = write_credentials_dir(&dir, &[ANTHROPIC]);
        fs::write(provider_accounts_root(&dir), NOT_A_PROVIDER_ACCOUNT).unwrap();

        assert!(ensure_legacy_auth_migrated(&dir).is_some(), "{FAILED_KEPT}");

        fs::remove_file(provider_accounts_root(&dir)).unwrap();
        fs::rename(credentials_root(&dir), provider_accounts_root(&dir)).unwrap();
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(provider_account),
            "{FAILED_KEPT}"
        );
    }

    #[test]
    fn an_accounts_directory_alone_moves_nothing() {
        let (_temp, dir) = state();
        let provider_account = api_key_account(API_KEY, MODIFIED_MS);
        save_provider_account(&dir, &default_id(ANTHROPIC), &provider_account).unwrap();

        assert_eq!(
            migrate_credentials_dir(&dir).unwrap(),
            CredentialsMove::Absent,
            "{ACCOUNTS_UNTOUCHED}"
        );
        assert!(!credentials_root(&dir).exists(), "{ACCOUNTS_UNTOUCHED}");
        assert_eq!(
            load_provider_account(&dir, &default_id(ANTHROPIC)).unwrap(),
            Some(provider_account),
            "{ACCOUNTS_UNTOUCHED}"
        );
    }
}
