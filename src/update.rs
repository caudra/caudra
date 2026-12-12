use std::collections::HashSet;
#[cfg(unix)]
use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Write};
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use caudra_config::client::{self, HttpClient, RequestTimeoutExt, Response};
use caudra_config::config_file;
use caudra_storage::version::{self, Release, UpdateChannel, VersionError};
use caudra_storage::{StateDir, StorageError};
use caudra_ui::update::UpdateFlow;
use http::{Request, Uri};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::Builder;

#[cfg(not(windows))]
use archive::{ARCHIVE_ENV, Archive};

mod archive;
#[cfg(windows)]
mod windows;

const RELEASE_DOWNLOAD_URL: &str = "https://github.com/caudra/caudra/releases/download";
const CHECKSUM_FILE: &str = "sha256sums.txt";
const INSTALLER_BYTES: u64 = 1024 * 1024;
const CHECKSUM_BYTES: u64 = 64 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const LOW_SPEED_BYTES: u64 = 1024;
const LOW_SPEED_WINDOW: Duration = Duration::from_secs(30);
const REDIRECT_LIMIT: u32 = 5;
const CHECKSUM_INVALID: &str = "invalid release checksum manifest";
const CHECKSUM_MISSING: &str = "release checksum manifest must list the asset exactly once";
const CHECKSUM_MISMATCH: &str = "release installer checksum mismatch";
const BACKUP_FILENAME: &str = "caudra_backup";
const INSTALL_DIR_ENV: &str = "CAUDRA_INSTALL_DIR";
#[cfg(not(windows))]
const BINARY: &str = "caudra";
const BACKUP_BINARY: &str = "binary";
const BACKUP_LICENSES: &str = "licenses";
const LEGACY_MARKER: &str = "no-license-bundle";
const LEGACY_CONTENT: &str = "The previous installation did not contain a license bundle.\n";
const LICENSE_MANIFEST: &str = "manifest.json";
const LICENSE_NOTICE: &str = "NOTICE";
const LICENSE_ATTRIBUTION: &str = "ATTRIBUTION.txt";
const COMPACT_MARKER: &str = "CAUDRA-ATTRIBUTION compact-v2";
const ATTRIBUTION_FORMAT_PREFIX: &[u8] = b"CAUDRA-ATTRIBUTION ";
const COMPACT_FILES: [&str; 5] = [
    "LICENSE",
    LICENSE_NOTICE,
    "THIRD_PARTY_NOTICES.txt",
    LICENSE_ATTRIBUTION,
    "attribution.tar.gz",
];
const BUNDLE_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const BUNDLE_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const HASH_BUFFER_BYTES: usize = 32 * 1024;
#[cfg(windows)]
const UNSAFE_FILE_ATTRIBUTES: u32 = 0x440;
#[cfg(not(windows))]
const SNAPSHOT_ENV: &str = "CAUDRA_UPDATE_SNAPSHOT";
const RESTORE_PREFIX: &str = ".caudra-rollback.";
const LEGACY_WARNING: &str =
    "Warning: this backup predates retained license bundles; no matching notices are available.";
const RESTORE_SCRIPT: &str = r#"
set -eu
source_binary=$1
source_licenses=$2
dest_binary=$3
dest_licenses=$4

check_path() {
    path=$1
    while [ "$path" != / ] && [ "$path" != . ]; do
        [ ! -L "$path" ] || { echo "refusing symlink: $path" >&2; exit 1; }
        path=$(dirname -- "$path")
    done
}
check_path "$dest_binary"
check_path "$dest_licenses"
[ -f "$dest_binary" ] || exit 1
[ ! -e "$dest_licenses" ] || [ -d "$dest_licenses" ] || exit 1
mkdir -p -- "$(dirname -- "$dest_licenses")"
binary_stage=$(mktemp -d "$(dirname -- "$dest_binary")/.caudra-rollback.XXXXXX")
license_stage=$(mktemp -d "$(dirname -- "$dest_licenses")/.caudra-rollback.XXXXXX")
licenses_saved=false
licenses_installed=false
committed=false
recover() {
    status=$?
    trap - EXIT HUP INT TERM
    if [ "$committed" = false ]; then
        if [ "$licenses_installed" = true ]; then
            mv -- "$dest_licenses" "$license_stage/failed" || exit 1
        fi
        if [ "$licenses_saved" = true ]; then
            mv -- "$license_stage/previous" "$dest_licenses" || exit 1
        fi
        echo "Rollback failed; recovery files, if any: $binary_stage and $license_stage" >&2
    fi
    exit "$status"
}
trap recover EXIT
trap 'exit 1' HUP INT TERM
cp -p -- "$dest_binary" "$binary_stage/next"
cat -- "$source_binary" > "$binary_stage/next"
if [ -n "$source_licenses" ]; then
    cp -R -- "$source_licenses" "$license_stage/next"
fi
if [ -e "$dest_licenses" ]; then
    mv -- "$dest_licenses" "$license_stage/previous"
    licenses_saved=true
fi
if [ -n "$source_licenses" ]; then
    mv -- "$license_stage/next" "$dest_licenses"
    licenses_installed=true
fi
mv -- "$binary_stage/next" "$dest_binary"
committed=true
rmdir -- "$binary_stage" || :
if [ "${5:-retain}" = compact ] || [ ! -e "$license_stage/previous" ]; then
    rm -rf -- "$license_stage"
else
    echo "Displaced licenses retained at $license_stage"
fi
"#;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("failed to fetch {url}: {source}")]
    Fetch {
        url: String,
        #[source]
        source: io::Error,
    },

    #[error("{0}")]
    Integrity(&'static str),

    #[error("this installation is managed by {0}; update it through that package manager")]
    Managed(&'static str),

    #[cfg(windows)]
    #[error("could not update {path}: {source}")]
    Install { path: PathBuf, source: io::Error },

    #[error("failed to determine current binary path: {0}")]
    CurrentExe(std::io::Error),

    #[cfg(not(windows))]
    #[error("failed to back up binary and licenses to {path}: {source}")]
    Backup {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[cfg(not(windows))]
    #[error("failed to write install script: {0}")]
    WriteScript(std::io::Error),

    #[error("failed to execute install script: {0}")]
    #[cfg(not(windows))]
    ExecScript(std::io::Error),

    #[error("install script failed with exit code {0:?}")]
    #[cfg(not(windows))]
    InstallFailed(Option<i32>),

    #[error("could not download the release archive ({0})")]
    Download(io::Error),

    #[error("no backup found at {0}")]
    NoBackup(PathBuf),

    #[error("failed to restore backup from {path}: {source}")]
    Restore {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("cannot access data directory: {0}")]
    Storage(#[from] StorageError),

    #[error("failed to check latest version: {0}")]
    VersionCheck(#[from] VersionError),
}

/// What a call to [`update`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Updated {
    /// The release is installed as this binary.
    Installed(PathBuf),
    /// Nothing was installed: no newer release, or the script was declined.
    Current,
}

/// What updating from the interactive UI's banner does for this binary.
pub fn flow(ephemeral: bool) -> UpdateFlow {
    match current_exe_resolved() {
        Ok(exe) => flow_for(&exe, ephemeral),
        Err(error) => UpdateFlow::Unavailable(error.to_string()),
    }
}

/// An ephemeral run keeps no sessions to reopen.
fn flow_for(exe: &Path, ephemeral: bool) -> UpdateFlow {
    match package_manager(exe) {
        Some(manager) => UpdateFlow::Unavailable(UpdateError::Managed(manager).to_string()),
        None if ephemeral => UpdateFlow::Exit,
        None => UpdateFlow::Restart,
    }
}

fn asset_url(release: &Release, name: &str) -> String {
    format!("{RELEASE_DOWNLOAD_URL}/{}/{name}", release.tag)
}

/// Follows redirects by hand so every hop stays on an allowed HTTPS origin.
/// `deadline` bounds the whole transfer; without one, only a stall ends it.
fn open_asset(url: &str, deadline: Option<Duration>) -> io::Result<Response> {
    let builder = client::builder(&caudra_config::https_proxy_route())
        .map_err(io::Error::other)?
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(LOW_SPEED_WINDOW);
    let client = HttpClient::build(builder)?;
    let started = Instant::now();
    let mut next = url.to_owned();
    for _ in 0..=REDIRECT_LIMIT {
        if !asset_url_allowed(&next) {
            return Err(io::Error::other(
                "release asset redirect is not an allowed HTTPS origin",
            ));
        }
        let mut request = Request::get(&next);
        if let Some(deadline) = deadline {
            let timeout = deadline
                .checked_sub(started.elapsed())
                .filter(|duration| !duration.is_zero())
                .ok_or_else(|| io::Error::other("release asset download timed out"))?;
            request = request.timeout(timeout);
        }
        let request = request.body(Vec::new()).map_err(io::Error::other)?;
        let response = client.send_blocking(request)?;
        if response.status().is_redirection() {
            next = response
                .headers()
                .get("Location")
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| io::Error::other("release asset redirect has no valid location"))?
                .to_owned();
            continue;
        }
        if !response.status().is_success() {
            return Err(io::Error::other(format!("HTTP {}", response.status())));
        }
        return Ok(
            response.map(|body| body.with_low_speed_limit(LOW_SPEED_BYTES, LOW_SPEED_WINDOW))
        );
    }
    Err(io::Error::other("release asset redirect limit exceeded"))
}

fn fetch_asset(url: &str, limit: u64) -> Result<Vec<u8>, UpdateError> {
    let fetch = || -> io::Result<Vec<u8>> {
        let response = open_asset(url, Some(FETCH_TIMEOUT))?;
        let mut bytes = Vec::new();
        response
            .into_body()
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let bytes = fetch().map_err(|source| UpdateError::Fetch {
        url: url.to_owned(),
        source,
    })?;
    if bytes.len() as u64 > limit {
        return Err(UpdateError::Integrity(
            "release asset exceeds download limit",
        ));
    }
    Ok(bytes)
}

fn asset_url_allowed(url: &str) -> bool {
    url.parse::<Uri>().is_ok_and(|uri| {
        uri.scheme_str() == Some("https")
            && matches!(uri.port_u16(), None | Some(443))
            && matches!(
                uri.host(),
                Some(
                    "github.com"
                        | "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                )
            )
    })
}

fn expected_digest(manifest: &[u8], name: &str) -> Result<[u8; 32], UpdateError> {
    let text =
        std::str::from_utf8(manifest).map_err(|_| UpdateError::Integrity(CHECKSUM_INVALID))?;
    let mut expected = None;
    let mut names = HashSet::new();
    for line in text.lines() {
        let (hash, filename) = line
            .split_once("  ")
            .ok_or(UpdateError::Integrity(CHECKSUM_INVALID))?;
        if hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || !filename
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !filename
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
        {
            return Err(UpdateError::Integrity(CHECKSUM_INVALID));
        }
        if filename == name && expected.replace(hash).is_some() {
            return Err(UpdateError::Integrity(CHECKSUM_MISSING));
        }
        if !names.insert(filename) {
            return Err(UpdateError::Integrity(CHECKSUM_INVALID));
        }
    }
    let expected = expected.ok_or(UpdateError::Integrity(CHECKSUM_MISSING))?;
    let mut digest = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&expected[index * 2..index * 2 + 2], 16)
            .map_err(|_| UpdateError::Integrity(CHECKSUM_INVALID))?;
    }
    Ok(digest)
}

fn verify_checksum(manifest: &[u8], name: &str, bytes: &[u8]) -> Result<(), UpdateError> {
    if Sha256::digest(bytes).as_slice() != expected_digest(manifest, name)? {
        return Err(UpdateError::Integrity(CHECKSUM_MISMATCH));
    }
    Ok(())
}

fn fetch_script(release: &Release, checksums: &[u8]) -> Result<String, UpdateError> {
    let name = if cfg!(windows) {
        "install.ps1"
    } else {
        "install.sh"
    };
    let bytes = fetch_asset(&asset_url(release, name), INSTALLER_BYTES)?;
    verify_checksum(checksums, name, &bytes)?;
    String::from_utf8(bytes).map_err(|_| UpdateError::Integrity("release installer is not UTF-8"))
}

#[cfg(not(windows))]
fn backup_binary(exe_path: &Path, storage: &StateDir) -> Result<PathBuf, UpdateError> {
    let backup_path = storage.path().join(BACKUP_FILENAME);
    save_snapshot(exe_path, &backup_path).map_err(|source| UpdateError::Backup {
        path: backup_path.clone(),
        source,
    })?;
    Ok(backup_path)
}

fn license_path(exe_path: &Path) -> io::Result<PathBuf> {
    let prefix = exe_path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("binary path has no installation prefix"))?;
    Ok(prefix.join("share/licenses/caudra"))
}

fn check_path(path: &Path) -> io::Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if unsafe_metadata(&metadata) => {
                return Err(io::Error::other(format!(
                    "refusing symlink, reparse point or special file at {}",
                    ancestor.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn unsafe_metadata(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    if metadata.file_attributes() & UNSAFE_FILE_ATTRIBUTES != 0 {
        return true;
    }
    !metadata.is_file() && !metadata.is_dir()
}

fn check_tree(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if unsafe_metadata(&metadata) {
        return Err(io::Error::other(
            "license tree contains an unsafe file type",
        ));
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            check_tree(&entry?.path())?;
        }
    }
    Ok(())
}

fn check_bundle(path: &Path) -> io::Result<()> {
    check_path(path)?;
    check_tree(path)?;
    for required in [LICENSE_MANIFEST, LICENSE_NOTICE, LICENSE_ATTRIBUTION] {
        let required = path.join(required);
        let metadata = fs::symlink_metadata(&required)?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(io::Error::other(format!(
                "missing or empty license bundle file: {}",
                required.display()
            )));
        }
    }
    let manifest = read_bundle_manifest(path)?;
    let mut marker = Vec::new();
    fs::File::open(path.join(LICENSE_ATTRIBUTION))?
        .take(COMPACT_MARKER.len() as u64 + 1)
        .read_to_end(&mut marker)?;
    let compact = marker.strip_suffix(b"\n").unwrap_or(&marker) == COMPACT_MARKER.as_bytes();
    match (manifest.schema_version, manifest.layout.as_deref(), compact) {
        (1, None | Some("expanded"), false) if !marker.starts_with(ATTRIBUTION_FORMAT_PREFIX) => {
            return Ok(());
        }
        (2, Some("compact"), true) => {}
        _ => {
            return Err(io::Error::other(
                "unsupported or inconsistent bundle layout",
            ));
        }
    }
    if manifest.target.as_deref().is_none_or(str::is_empty) {
        return Err(io::Error::other("compact bundle has no target"));
    }
    let files = manifest
        .files
        .ok_or_else(|| io::Error::other("compact bundle has no file inventory"))?;
    if files.len() != COMPACT_FILES.len() || fs::read_dir(path)?.count() != COMPACT_FILES.len() + 1
    {
        return Err(io::Error::other(
            "compact bundle must contain exactly six files",
        ));
    }
    let mut seen = HashSet::new();
    for file in files {
        if !COMPACT_FILES.contains(&file.path.as_str()) || !seen.insert(file.path.clone()) {
            return Err(io::Error::other("invalid compact file inventory"));
        }
        let source = path.join(&file.path);
        let metadata = fs::symlink_metadata(&source)?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > BUNDLE_FILE_BYTES {
            return Err(io::Error::other("invalid compact file type or size"));
        }
        let mut source = fs::File::open(source)?;
        let mut hash = Sha256::new();
        let mut buffer = [0; HASH_BUFFER_BYTES];
        loop {
            let count = source.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        let digest: String = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if digest != file.sha256 {
            return Err(io::Error::other("compact file checksum mismatch"));
        }
    }
    Ok(())
}

fn is_complete_compact_bundle(path: &Path) -> bool {
    check_bundle(path).is_ok()
        && read_bundle_manifest(path).is_ok_and(|manifest| manifest.schema_version == 2)
}

#[derive(Deserialize)]
struct BundleManifest {
    schema_version: u64,
    layout: Option<String>,
    target: Option<String>,
    files: Option<Vec<BundleFile>>,
}

#[derive(Deserialize)]
struct BundleFile {
    path: String,
    sha256: String,
}

fn read_bundle_manifest(path: &Path) -> io::Result<BundleManifest> {
    let file = fs::File::open(path.join(LICENSE_MANIFEST))?;
    if file.metadata()?.len() > BUNDLE_MANIFEST_BYTES {
        return Err(io::Error::other("bundle manifest too large"));
    }
    serde_json::from_reader(file.take(BUNDLE_MANIFEST_BYTES)).map_err(io::Error::other)
}

fn copy_tree(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let destination = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &destination)?;
        } else if entry.file_type()?.is_file() {
            fs::copy(entry.path(), destination)?;
        } else {
            return Err(io::Error::other("license tree contains a non-regular file"));
        }
    }
    Ok(())
}

fn snapshot_licenses(backup: &Path) -> io::Result<Option<PathBuf>> {
    check_path(backup)?;
    check_tree(backup)?;
    if !fs::metadata(backup.join(BACKUP_BINARY))?.is_file() {
        return Err(io::Error::other("backup binary is not a regular file"));
    }
    let licenses = backup.join(BACKUP_LICENSES);
    let legacy = backup.join(LEGACY_MARKER);
    for entry in fs::read_dir(backup)? {
        let name = entry?.file_name();
        if name != BACKUP_BINARY && name != BACKUP_LICENSES && name != LEGACY_MARKER {
            return Err(io::Error::other("backup contains unrecognized files"));
        }
    }
    if licenses.try_exists()? && !legacy.try_exists()? {
        check_bundle(&licenses)?;
        Ok(Some(licenses))
    } else if !licenses.try_exists()? && fs::read_to_string(legacy)? == LEGACY_CONTENT {
        Ok(None)
    } else {
        Err(io::Error::other("backup has inconsistent license metadata"))
    }
}

fn save_snapshot(exe_path: &Path, backup: &Path) -> io::Result<()> {
    check_path(exe_path)?;
    check_path(backup)?;
    if backup.try_exists()? && fs::metadata(backup)?.is_dir() {
        snapshot_licenses(backup)?;
    } else if backup.try_exists()? && !fs::metadata(backup)?.is_file() {
        return Err(io::Error::other("backup is not a regular file or snapshot"));
    }
    let licenses = license_path(exe_path)?;
    check_path(&licenses)?;
    let has_licenses = licenses.try_exists()?;
    if has_licenses {
        check_bundle(&licenses)?;
    }
    let parent = backup
        .parent()
        .ok_or_else(|| io::Error::other("backup path has no parent"))?;
    let staging = Builder::new()
        .prefix(".caudra-backup-")
        .tempdir_in(parent)?;
    let next = staging.path().join("next");
    fs::create_dir(&next)?;
    fs::copy(exe_path, next.join(BACKUP_BINARY))?;
    if has_licenses {
        copy_tree(&licenses, &next.join(BACKUP_LICENSES))?;
    } else {
        fs::write(next.join(LEGACY_MARKER), LEGACY_CONTENT)?;
        eprintln!("{LEGACY_WARNING}");
    }
    let previous = staging.path().join("previous");
    if backup.try_exists()? {
        fs::rename(backup, &previous)?;
    }
    if let Err(error) = fs::rename(&next, backup) {
        if previous.try_exists()?
            && let Err(recovery) = fs::rename(&previous, backup)
        {
            let retained = staging.keep();
            return Err(io::Error::other(format!(
                "{error}; backup recovery failed: {recovery}; previous backup retained at {}",
                retained.display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(any(not(windows), test))]
fn installer_command(script: &Path, install_dir: &Path, tag: &str) -> Command {
    let mut command = Command::new("sh");
    command
        .arg(script)
        .arg(tag)
        .env(INSTALL_DIR_ENV, install_dir);
    command
}

#[cfg(not(windows))]
fn execute_script(
    script: &str,
    install_dir: &Path,
    tag: &str,
    backup: &Path,
    archive: Option<&Archive>,
) -> Result<(), UpdateError> {
    let mut tmp = tempfile::NamedTempFile::new().map_err(UpdateError::WriteScript)?;
    tmp.write_all(script.as_bytes())
        .map_err(UpdateError::WriteScript)?;
    tmp.flush().map_err(UpdateError::WriteScript)?;

    let mut command = installer_command(tmp.path(), install_dir, tag);
    command.env(SNAPSHOT_ENV, backup);
    match archive {
        Some(archive) => command.env(ARCHIVE_ENV, archive.path()),
        None => command.env_remove(ARCHIVE_ENV),
    };
    let status = command.status().map_err(UpdateError::ExecScript)?;

    if !status.success() {
        return Err(UpdateError::InstallFailed(status.code()));
    }
    Ok(())
}

fn current_exe_resolved() -> Result<PathBuf, UpdateError> {
    std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(UpdateError::CurrentExe)
}

#[cfg(unix)]
fn needs_sudo(path: &Path) -> bool {
    let Some(dir) = path.ancestors().skip(1).find(|dir| dir.exists()) else {
        return false;
    };
    let Ok(cpath) = CString::new(dir.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    unsafe { libc::access(cpath.as_ptr(), libc::W_OK) != 0 }
}

#[cfg(not(unix))]
fn needs_sudo(_path: &Path) -> bool {
    false
}

fn restore_backup(backup_path: &Path, exe_path: &Path) -> Result<(), UpdateError> {
    let err = |e| UpdateError::Restore {
        path: backup_path.to_path_buf(),
        source: e,
    };

    check_path(backup_path).map_err(err)?;
    check_path(exe_path).map_err(err)?;
    let licenses = license_path(exe_path).map_err(err)?;
    check_path(&licenses).map_err(err)?;
    if licenses.try_exists().map_err(err)? {
        check_tree(&licenses).map_err(err)?;
    }
    let (binary, saved_licenses) = if fs::metadata(backup_path).map_err(err)?.is_dir() {
        (
            backup_path.join(BACKUP_BINARY),
            snapshot_licenses(backup_path).map_err(err)?,
        )
    } else {
        if licenses.try_exists().map_err(err)? {
            return Err(err(io::Error::other(
                "old binary-only backup has no license record; refusing to replace an installation with a license bundle",
            )));
        }
        check_tree(backup_path).map_err(err)?;
        (backup_path.to_path_buf(), None)
    };
    if saved_licenses.is_none() {
        eprintln!("{LEGACY_WARNING}");
    }
    let sudo = needs_sudo(exe_path) || needs_sudo(&licenses);
    if !sudo {
        return restore_files(&binary, saved_licenses.as_deref(), exe_path, &licenses).map_err(err);
    }
    println!("Restoring to {} (requires sudo)...", exe_path.display());
    let status = Command::new("sudo")
        .arg("sh")
        .args(["-c", RESTORE_SCRIPT, "caudra-restore"])
        .arg(binary)
        .arg(saved_licenses.as_deref().unwrap_or_else(|| Path::new("")))
        .arg(exe_path)
        .arg(&licenses)
        .arg(if is_complete_compact_bundle(&licenses) {
            "compact"
        } else {
            "retain"
        })
        .status()
        .map_err(err)?;
    if !status.success() {
        return Err(err(io::Error::other(format!(
            "restore failed with exit code {:?}",
            status.code()
        ))));
    }
    Ok(())
}

fn restore_files(
    binary: &Path,
    saved_licenses: Option<&Path>,
    exe_path: &Path,
    licenses: &Path,
) -> io::Result<()> {
    let binary_parent = exe_path
        .parent()
        .ok_or_else(|| io::Error::other("binary path has no parent"))?;
    let license_parent = licenses
        .parent()
        .ok_or_else(|| io::Error::other("license path has no parent"))?;
    fs::create_dir_all(license_parent)?;
    let binary_stage = Builder::new()
        .prefix(RESTORE_PREFIX)
        .tempdir_in(binary_parent)?;
    let license_stage = Builder::new()
        .prefix(RESTORE_PREFIX)
        .tempdir_in(license_parent)?;
    fs::copy(binary, binary_stage.path().join("next"))?;
    if let Some(saved) = saved_licenses {
        copy_tree(saved, &license_stage.path().join("next"))?;
    }
    let remove_displaced = is_complete_compact_bundle(licenses);
    let license_stage = license_stage.keep();
    replace_installation(binary_stage.path(), &license_stage, exe_path, licenses)?;
    #[cfg(windows)]
    if let Err(error) = cleanup_displaced(&license_stage, remove_displaced) {
        eprintln!(
            "warning: could not clean up {}: {error}",
            license_stage.display()
        );
    }
    #[cfg(not(windows))]
    cleanup_displaced(&license_stage, remove_displaced)?;
    Ok(())
}

fn cleanup_displaced(license_stage: &Path, remove_displaced: bool) -> io::Result<()> {
    if remove_displaced || !license_stage.join("previous").try_exists()? {
        fs::remove_dir_all(license_stage)?;
    } else {
        println!("Displaced licenses retained at {}", license_stage.display());
    }
    Ok(())
}

fn replace_installation(
    binary_stage: &Path,
    license_stage: &Path,
    exe_path: &Path,
    licenses: &Path,
) -> io::Result<()> {
    let previous = license_stage.join("previous");
    if licenses.try_exists()? {
        fs::rename(licenses, &previous)?;
    }
    let next = license_stage.join("next");
    let mut installed = false;
    let result = (|| {
        if next.try_exists()? {
            fs::rename(&next, licenses)?;
            installed = true;
        }
        #[cfg(windows)]
        return windows::publish(&binary_stage.join("next"), exe_path);
        #[cfg(not(windows))]
        fs::rename(binary_stage.join("next"), exe_path)
    })();
    if let Err(error) = result {
        let recovery = (|| {
            if installed {
                fs::rename(licenses, license_stage.join("failed"))?;
            }
            if previous.try_exists()? {
                fs::rename(previous, licenses)?;
            }
            Ok::<(), io::Error>(())
        })();
        return match recovery {
            Ok(()) => Err(error),
            Err(recovery) => Err(io::Error::other(format!(
                "{error}; license recovery failed: {recovery}; retained files at {}",
                license_stage.display()
            ))),
        };
    }
    Ok(())
}

fn prompt_yes(install_dir: &Path) -> bool {
    #[cfg(windows)]
    eprint!(
        "Install to {} without running PowerShell? [y/N] ",
        install_dir.display()
    );
    #[cfg(not(windows))]
    eprint!(
        "Install to {} using this script? [y/N] ",
        install_dir.display()
    );
    let _ = std::io::stderr().flush();
    let mut input = String::new();
    std::io::stdin().read_line(&mut input).is_ok() && input.trim().eq_ignore_ascii_case("y")
}

fn configured_channel() -> UpdateChannel {
    let load = || {
        let dir = config_file::resolve_config_dir()?;
        config_file::load_global_config(&config_file::global_config_path(&dir))
            .map(|config| config.settings.ui.update_channel.unwrap_or_default())
    };
    load().unwrap_or_else(|error| {
        eprintln!(
            "warning: cannot read update channel: {error}; using auto (override with --channel)"
        );
        UpdateChannel::Auto
    })
}

fn package_manager(exe: &Path) -> Option<&'static str> {
    if exe.starts_with("/nix/store") {
        return Some("Nix");
    }
    if exe.components().any(|part| part.as_os_str() == "Cellar") {
        return Some("Homebrew");
    }
    let cargo_record = exe.parent()?.parent()?.join(".crates2.json");
    let record: serde_json::Value = serde_json::from_slice(&fs::read(cargo_record).ok()?).ok()?;
    record
        .get("installs")?
        .as_object()?
        .values()
        .any(|entry| {
            entry
                .get("bins")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|bins| {
                    bins.iter()
                        .any(|bin| matches!(bin.as_str(), Some("caudra" | "caudra.exe")))
                })
        })
        .then_some("Cargo")
}

#[cfg(windows)]
pub fn cleanup_previous() {
    if let Ok(exe) = current_exe_resolved() {
        windows::cleanup(&exe);
    }
}

pub fn update(
    channel: Option<UpdateChannel>,
    show_script: bool,
    skip_confirm: bool,
) -> Result<Updated, UpdateError> {
    let exe_path = current_exe_resolved()?;
    if let Some(manager) = package_manager(&exe_path) {
        return Err(UpdateError::Managed(manager));
    }
    let channel = channel.unwrap_or_else(configured_channel);
    let release = version::fetch_release(channel, &caudra_config::proxy_env())?;
    if !version::is_newer(&release.version, version::CURRENT) {
        println!(
            "No newer eligible release (installed v{}, selected {}).",
            version::CURRENT,
            release.tag
        );
        return Ok(Updated::Current);
    }

    println!(
        "Updating Caudra from v{} to {}",
        version::CURRENT,
        release.tag
    );

    let install_dir = match std::env::var_os(INSTALL_DIR_ENV).filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => exe_path
            .parent()
            .ok_or_else(|| {
                UpdateError::CurrentExe(std::io::Error::other(
                    "binary path has no parent directory",
                ))
            })?
            .to_path_buf(),
    };
    let storage = StateDir::resolve()?;

    let checksums = fetch_asset(&asset_url(&release, CHECKSUM_FILE), CHECKSUM_BYTES)?;
    #[cfg(not(windows))]
    let script = fetch_script(&release, &checksums)?;

    if show_script {
        #[cfg(windows)]
        let script = fetch_script(&release, &checksums)?;
        println!("{script}");
        if !skip_confirm && !prompt_yes(&install_dir) {
            println!("Aborted.");
            return Ok(Updated::Current);
        }
    }

    #[cfg(windows)]
    let installed = {
        if install_dir
            .canonicalize()
            .map_err(UpdateError::CurrentExe)?
            != exe_path.parent().unwrap_or(&exe_path)
        {
            return Err(UpdateError::Integrity(
                "CAUDRA_INSTALL_DIR must point to the running binary's directory for an in-place update",
            ));
        }
        let target = version::current_target()?;
        let archive = archive::download(&release, &checksums, target)?;
        windows::install(
            archive.path(),
            target,
            &exe_path,
            &storage.path().join(BACKUP_FILENAME),
        )
        .map_err(|source| UpdateError::Install {
            path: exe_path.clone(),
            source,
        })?;
        exe_path
    };

    #[cfg(not(windows))]
    let installed = {
        let archive = archive::download(&release, &checksums)?;
        let backup_path = backup_binary(&exe_path, &storage)?;
        execute_script(
            &script,
            &install_dir,
            &release.tag,
            &backup_path,
            archive.as_ref(),
        )?;
        install_dir.join(format!("{BINARY}{}", std::env::consts::EXE_SUFFIX))
    };
    println!(
        "Updated to {}. Run `caudra rollback` to return to v{}.",
        release.tag,
        version::CURRENT
    );
    Ok(Updated::Installed(installed))
}

pub fn rollback() -> Result<(), UpdateError> {
    let exe_path = current_exe_resolved()?;
    if let Some(manager) = package_manager(&exe_path) {
        return Err(UpdateError::Managed(manager));
    }
    let storage = StateDir::resolve()?;
    let backup_path = storage.path().join(BACKUP_FILENAME);

    #[cfg(windows)]
    let _locks = windows::lock_installation(&exe_path, &backup_path).map_err(|source| {
        UpdateError::Restore {
            path: backup_path.clone(),
            source,
        }
    })?;
    if !backup_path.exists() {
        return Err(UpdateError::NoBackup(backup_path));
    }

    restore_backup(&backup_path, &exe_path)?;

    println!("Restored previous version.");

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(windows)]
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    #[cfg(unix)]
    use std::process::Command;

    use sha2::{Digest, Sha256};
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;
    #[cfg(windows)]
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[cfg(unix)]
    use super::RESTORE_SCRIPT;
    use super::{
        BACKUP_BINARY, BACKUP_FILENAME, BACKUP_LICENSES, CHECKSUM_INVALID, CHECKSUM_MISMATCH,
        CHECKSUM_MISSING, INSTALL_DIR_ENV, LEGACY_CONTENT, LEGACY_MARKER, LICENSE_ATTRIBUTION,
        LICENSE_MANIFEST, LICENSE_NOTICE, RESTORE_PREFIX, UpdateError, asset_url_allowed, flow_for,
        installer_command, license_path, needs_sudo, package_manager, replace_installation,
        restore_backup, save_snapshot, snapshot_licenses, verify_checksum,
    };
    use super::{COMPACT_FILES, COMPACT_MARKER, check_bundle, is_complete_compact_bundle};
    use caudra_ui::update::UpdateFlow;

    const OLD_BINARY: &str = "previous executable";
    const NEW_BINARY: &str = "current executable";
    const OLD_NOTICE: &str = "previous notices";
    const NEW_NOTICE: &str = "current notices";
    const MANIFEST: &str = "{\"schema_version\": 1}";
    const EXTRA_FILE: &str = "user-file.txt";
    const EXTRA_CONTENT: &str = "retain this unrelated file";
    const INSTALLER_NAME: &str = "install.sh";
    const INSTALLER_CONTENT: &[u8] = b"set -eu\n";
    const RELEASE_TAG: &str = "v0.2.0-preview.1";
    const COMPACT_TARGET: &str = "x86_64-unknown-linux-musl";
    #[cfg(windows)]
    const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";
    #[cfg(windows)]
    const WINDOWS_BINARY: &[u8] = b"MZ test release";
    const COMPANION: &[u8] = &[
        31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 237, 205, 49, 10, 131, 64, 20, 132, 225, 87, 123, 10,
        241, 0, 225, 169, 155, 20, 185, 76, 88, 194, 138, 6, 92, 193, 103, 108, 130, 119, 119, 147,
        38, 96, 31, 17, 242, 127, 205, 12, 211, 76, 239, 99, 215, 4, 155, 78, 15, 27, 162, 252,
        134, 38, 23, 231, 62, 153, 108, 83, 181, 58, 127, 251, 123, 47, 213, 185, 90, 114, 149, 29,
        60, 109, 242, 99, 186, 151, 255, 244, 42, 236, 222, 134, 222, 223, 230, 48, 90, 55, 196,
        226, 90, 46, 153, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 142, 110, 5, 22, 68, 234, 21,
        0, 40, 0, 0,
    ];
    #[cfg(unix)]
    const FAIL_BINARY_RENAME: &str = r#"
mv() {
    [ "$3" != "$FAIL_DESTINATION" ] || return 73
    command mv "$@"
}
"#;
    #[cfg(unix)]
    const RENAME_FAILURE_STATUS: i32 = 73;
    #[cfg(unix)]
    const INSTALLED_MODE: u32 = 0o750;
    #[cfg(unix)]
    const SNAPSHOT_MODE: u32 = 0o600;
    #[cfg(unix)]
    const PERMISSION_MASK: u32 = 0o7777;

    #[test_case("https://github.com/caudra/caudra/releases/download/v0.2.0/install.sh", true; "canonical")]
    #[test_case("https://release-assets.githubusercontent.com/asset", true; "github_cdn")]
    #[test_case("http://github.com/asset", false; "no_downgrade")]
    #[test_case("https://github.com.attacker.example/asset", false; "not_github")]
    #[test_case("https://github.com:444/asset", false; "nonstandard_port")]
    fn asset_redirects_stay_on_https_github(url: &str, allowed: bool) {
        assert_eq!(asset_url_allowed(url), allowed);
    }

    #[test_case("temp"; "ordinary_path")]
    #[test_case("user's directory"; "quoted_path")]
    fn windows_update_restores_in_place_without_a_shell(path: &str) {
        let (root, exe, _, backup) = installation(false);
        let destination = root
            .path()
            .canonicalize()
            .unwrap()
            .join(path)
            .join("bin/caudra.exe");
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::write(&destination, NEW_BINARY).unwrap();
        save_snapshot(&exe, &backup).unwrap();
        restore_backup(&backup, &destination).unwrap();
        assert_eq!(fs::read_to_string(destination).unwrap(), OLD_BINARY);
    }

    #[cfg(windows)]
    #[test_case(WINDOWS_TARGET, "caudra.exe", true; "matching_release")]
    #[test_case(COMPACT_TARGET, "caudra.exe", false; "wrong_target")]
    #[test_case(WINDOWS_TARGET, "../caudra.exe", false; "path_traversal")]
    fn windows_release_installs_and_rolls_back_as_a_pair(target: &str, name: &str, valid: bool) {
        let (root, exe, licenses, backup) = installation(true);
        let bundle = root.path().join(BACKUP_LICENSES);
        write_compact_bundle_for(&bundle, target);
        let archive = root.path().join("release.zip");
        let mut zip = ZipWriter::new(fs::File::create_new(&archive).unwrap());
        let options = SimpleFileOptions::default();
        zip.start_file(name, options).unwrap();
        zip.write_all(WINDOWS_BINARY).unwrap();
        zip.add_directory("licenses/", options).unwrap();
        for file in COMPACT_FILES.into_iter().chain([LICENSE_MANIFEST]) {
            zip.start_file(format!("licenses/{file}"), options).unwrap();
            zip.write_all(&fs::read(bundle.join(file)).unwrap())
                .unwrap();
        }
        zip.finish().unwrap();
        let result = super::windows::install(&archive, WINDOWS_TARGET, &exe, &backup);
        if valid {
            result.unwrap();
            assert_eq!(fs::read(&exe).unwrap(), WINDOWS_BINARY);
            assert!(is_complete_compact_bundle(&licenses));
            super::windows::cleanup(&exe);
            restore_backup(&backup, &exe).unwrap();
        } else {
            assert!(result.is_err());
            assert!(!backup.exists());
        }
        assert_eq!(fs::read_to_string(exe).unwrap(), OLD_BINARY);
        assert_eq!(
            fs::read_to_string(licenses.join(LICENSE_NOTICE)).unwrap(),
            OLD_NOTICE
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_rollback_refuses_an_invalid_backup_before_touching_files() {
        let (_root, exe, licenses, backup) = installation(true);
        save_snapshot(&exe, &backup).unwrap();
        fs::remove_file(backup.join(BACKUP_LICENSES).join(LICENSE_NOTICE)).unwrap();
        assert!(restore_backup(&backup, &exe).is_err());
        assert_eq!(fs::read_to_string(exe).unwrap(), OLD_BINARY);
        assert_eq!(
            fs::read_to_string(licenses.join(LICENSE_NOTICE)).unwrap(),
            OLD_NOTICE
        );
    }

    #[test_case(false; "one_matching_entry")]
    #[test_case(true; "uppercase_digest")]
    fn checksum_verifies_exact_installer(uppercase: bool) {
        let mut digest: String = Sha256::digest(INSTALLER_CONTENT)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if uppercase {
            digest.make_ascii_uppercase();
        }
        let manifest = format!("{digest}  {INSTALLER_NAME}\n");
        verify_checksum(manifest.as_bytes(), INSTALLER_NAME, INSTALLER_CONTENT).unwrap();
    }

    #[test_case("missing", CHECKSUM_MISSING; "missing_entry")]
    #[test_case("duplicate", CHECKSUM_MISSING; "duplicate_entry")]
    #[test_case("mismatch", CHECKSUM_MISMATCH; "corrupt_installer")]
    #[test_case("malformed", CHECKSUM_INVALID; "malformed_manifest")]
    fn installer_checksum_fails_closed(case: &str, expected: &str) {
        let digest: String = Sha256::digest(INSTALLER_CONTENT)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let line = format!("{digest}  {INSTALLER_NAME}\n");
        let manifest = match case {
            "missing" => format!("{digest}  another-file\n"),
            "duplicate" => line.repeat(2),
            "mismatch" => format!("{}  {INSTALLER_NAME}\n", "0".repeat(64)),
            _ => "invalid\n".to_owned(),
        };
        assert_eq!(
            verify_checksum(manifest.as_bytes(), INSTALLER_NAME, INSTALLER_CONTENT)
                .unwrap_err()
                .to_string(),
            expected
        );
    }

    #[test_case("prefix with spaces"; "spaces")]
    #[test_case("prefix's directory"; "quote")]
    fn installer_receives_exact_tag_and_destination(destination: &str) {
        let script = Path::new("downloaded installer.sh");
        let command = installer_command(script, Path::new(destination), RELEASE_TAG);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [script.as_os_str(), RELEASE_TAG.as_ref()]
        );
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == INSTALL_DIR_ENV && value == Some(destination.as_ref()))
        );
    }

    #[test_case("/nix/store/hash-caudra/bin/caudra", Some("Nix"); "nix")]
    #[test_case("/opt/homebrew/Cellar/caudra/0.2/bin/caudra", Some("Homebrew"); "homebrew")]
    #[test_case("/usr/local/bin/caudra", None; "unmanaged")]
    fn managed_installations_are_not_overwritten(exe: &str, expected: Option<&str>) {
        assert_eq!(package_manager(Path::new(exe)), expected);
    }

    #[test]
    fn a_managed_installation_says_where_to_update() {
        assert_eq!(
            flow_for(Path::new("/nix/store/hash-caudra/bin/caudra"), false),
            UpdateFlow::Unavailable(UpdateError::Managed("Nix").to_string())
        );
    }

    #[test_case(false => UpdateFlow::Restart; "restarts_onto_saved_sessions")]
    #[test_case(true => UpdateFlow::Exit; "an_ephemeral_run_has_nothing_to_reopen")]
    fn an_installer_build_updates_in_place(ephemeral: bool) -> UpdateFlow {
        flow_for(Path::new("/usr/local/bin/caudra"), ephemeral)
    }

    #[test_case(true; "cargo_owned")]
    #[test_case(false; "another_cargo_binary")]
    fn cargo_installation_record_is_respected(owned: bool) {
        let root = tempdir().unwrap();
        let bin = if owned { "caudra" } else { "another-cli" };
        fs::write(
            root.path().join(".crates2.json"),
            format!(r#"{{"installs":{{"package":{{"bins":["{bin}"]}}}}}}"#),
        )
        .unwrap();
        assert_eq!(
            package_manager(&root.path().join("bin/caudra")),
            owned.then_some("Cargo")
        );
    }

    fn installation(bundle: bool) -> (TempDir, PathBuf, PathBuf, PathBuf) {
        let root = tempdir().unwrap();
        let prefix = root
            .path()
            .canonicalize()
            .unwrap()
            .join("prefix with spaces");
        let exe = prefix.join("bin/caudra");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, OLD_BINARY).unwrap();
        let licenses = license_path(&exe).unwrap();
        if bundle {
            write_bundle(&licenses, OLD_NOTICE);
        }
        let backup = root.path().canonicalize().unwrap().join(BACKUP_FILENAME);
        (root, exe, licenses, backup)
    }

    fn write_bundle(path: &Path, notice: &str) {
        fs::create_dir_all(path.join("third-party/nested")).unwrap();
        fs::write(path.join(LICENSE_MANIFEST), MANIFEST).unwrap();
        fs::write(path.join(LICENSE_NOTICE), notice).unwrap();
        fs::write(path.join(LICENSE_ATTRIBUTION), notice).unwrap();
        fs::write(path.join("third-party/nested/LICENSE"), notice).unwrap();
    }

    fn write_compact_bundle(path: &Path) {
        write_compact_bundle_for(path, COMPACT_TARGET);
    }

    fn write_compact_bundle_for(path: &Path, target: &str) {
        fs::create_dir_all(path).unwrap();
        let mut files = Vec::new();
        for name in COMPACT_FILES {
            let content = match name {
                LICENSE_ATTRIBUTION => format!("{COMPACT_MARKER}\n").into_bytes(),
                "attribution.tar.gz" => COMPANION.to_owned(),
                _ => OLD_NOTICE.as_bytes().to_owned(),
            };
            fs::write(path.join(name), &content).unwrap();
            let digest: String = Sha256::digest(&content)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            files.push(serde_json::json!({"path": name, "sha256": digest}));
        }
        fs::write(
            path.join(LICENSE_MANIFEST),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": 2,
                "layout": "compact",
                "target": target,
                "files": files,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test_case(false; "compact_to_expanded")]
    #[test_case(true; "compact_to_compact")]
    fn compact_snapshot_and_rollback_keep_companion_compressed(compact: bool) {
        let (_root, exe, licenses, backup) = installation(false);
        write_compact_bundle(&licenses);
        save_snapshot(&exe, &backup).unwrap();
        fs::remove_dir_all(&licenses).unwrap();
        if compact {
            write_compact_bundle(&licenses);
        } else {
            write_bundle(&licenses, NEW_NOTICE);
        }
        fs::write(&exe, NEW_BINARY).unwrap();
        restore_backup(&backup, &exe).unwrap();
        assert_eq!(fs::read_to_string(&exe).unwrap(), OLD_BINARY);
        check_bundle(&licenses).unwrap();
        assert_eq!(
            fs::read_dir(&licenses).unwrap().count(),
            COMPACT_FILES.len() + 1
        );
        assert_eq!(
            fs::read(licenses.join("attribution.tar.gz")).unwrap(),
            COMPANION
        );
        if compact {
            assert!(
                fs::read_dir(licenses.parent().unwrap())
                    .unwrap()
                    .all(|entry| {
                        !entry
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .starts_with(RESTORE_PREFIX)
                    })
            );
        }
    }

    #[test_case("missing"; "missing_companion")]
    #[test_case("corrupt"; "corrupt_companion")]
    #[test_case("extra"; "extra_file")]
    #[test_case("directory"; "directory_companion")]
    #[test_case("schema"; "unsupported_schema")]
    #[test_case("marker"; "inconsistent_marker")]
    fn invalid_compact_backup_never_replaces_installation(case: &str) {
        let (_root, exe, licenses, backup) = installation(false);
        write_compact_bundle(&licenses);
        save_snapshot(&exe, &backup).unwrap();
        let saved = backup.join(BACKUP_LICENSES);
        match case {
            "missing" => fs::remove_file(saved.join("attribution.tar.gz")).unwrap(),
            "corrupt" => fs::write(saved.join("attribution.tar.gz"), NEW_NOTICE).unwrap(),
            "extra" => fs::write(saved.join(EXTRA_FILE), EXTRA_CONTENT).unwrap(),
            "directory" => {
                fs::remove_file(saved.join("attribution.tar.gz")).unwrap();
                fs::create_dir(saved.join("attribution.tar.gz")).unwrap();
            }
            "marker" => fs::write(saved.join(LICENSE_ATTRIBUTION), NEW_NOTICE).unwrap(),
            _ => fs::write(saved.join(LICENSE_MANIFEST), "{\"schema_version\":3}").unwrap(),
        }
        fs::write(&exe, NEW_BINARY).unwrap();
        assert!(restore_backup(&backup, &exe).is_err());
        assert_eq!(fs::read_to_string(exe).unwrap(), NEW_BINARY);
        check_bundle(&licenses).unwrap();
    }

    #[test_case("missing", false; "missing_current_companion")]
    #[test_case("corrupt", false; "corrupt_current_companion")]
    #[test_case("extra", false; "extra_current_file")]
    #[test_case("schema", false; "unsupported_current_schema")]
    #[test_case("manifest", false; "invalid_current_manifest")]
    #[cfg_attr(unix, test_case("missing", true; "privileged_missing_current_companion"))]
    #[cfg_attr(unix, test_case("corrupt", true; "privileged_corrupt_current_companion"))]
    #[cfg_attr(unix, test_case("extra", true; "privileged_extra_current_file"))]
    #[cfg_attr(unix, test_case("schema", true; "privileged_unsupported_current_schema"))]
    #[cfg_attr(unix, test_case("manifest", true; "privileged_invalid_current_manifest"))]
    fn valid_snapshot_restores_and_retains_damaged_current_bundle(case: &str, privileged: bool) {
        let (_root, exe, licenses, backup) = installation(false);
        write_compact_bundle(&licenses);
        save_snapshot(&exe, &backup).unwrap();
        fs::write(&exe, NEW_BINARY).unwrap();
        match case {
            "missing" => fs::remove_file(licenses.join("attribution.tar.gz")).unwrap(),
            "corrupt" => fs::write(licenses.join("attribution.tar.gz"), NEW_NOTICE).unwrap(),
            "extra" => fs::write(licenses.join(EXTRA_FILE), EXTRA_CONTENT).unwrap(),
            "schema" => {
                fs::write(licenses.join(LICENSE_MANIFEST), "{\"schema_version\":3}").unwrap()
            }
            _ => fs::write(licenses.join(LICENSE_MANIFEST), NEW_NOTICE).unwrap(),
        }
        let contents = |path: &Path| {
            let mut files: Vec<_> = fs::read_dir(path)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.file_name(), fs::read(entry.path()).unwrap())
                })
                .collect();
            files.sort_by(|left, right| left.0.cmp(&right.0));
            files
        };
        let damaged = contents(&licenses);
        assert!(!is_complete_compact_bundle(&licenses));
        if privileged {
            #[cfg(unix)]
            {
                let status = Command::new("sh")
                    .args(["-c", RESTORE_SCRIPT, "caudra-restore-test"])
                    .arg(backup.join(BACKUP_BINARY))
                    .arg(snapshot_licenses(&backup).unwrap().unwrap())
                    .arg(&exe)
                    .arg(&licenses)
                    .arg(if is_complete_compact_bundle(&licenses) {
                        "compact"
                    } else {
                        "retain"
                    })
                    .status()
                    .unwrap();
                assert!(status.success());
            }
        } else {
            restore_backup(&backup, &exe).unwrap();
        }
        assert_eq!(fs::read_to_string(exe).unwrap(), OLD_BINARY);
        check_bundle(&licenses).unwrap();
        assert_eq!(contents(&retained_licenses(&licenses)), damaged);
    }

    fn retained_licenses(licenses: &Path) -> PathBuf {
        fs::read_dir(licenses.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(RESTORE_PREFIX)
            })
            .unwrap()
            .join("previous")
    }

    #[test_case(true; "complete_bundle")]
    #[test_case(false; "explicit_legacy_install")]
    fn snapshot_and_restore_preserve_the_pair(bundle: bool) {
        let (_root, exe, licenses, backup) = installation(bundle);
        save_snapshot(&exe, &backup).unwrap();
        assert_eq!(
            fs::read_to_string(backup.join(BACKUP_BINARY)).unwrap(),
            OLD_BINARY
        );
        assert_eq!(snapshot_licenses(&backup).unwrap().is_some(), bundle);
        if !bundle {
            assert_eq!(
                fs::read_to_string(backup.join(LEGACY_MARKER)).unwrap(),
                LEGACY_CONTENT
            );
        }
        fs::write(&exe, NEW_BINARY).unwrap();
        write_bundle(&licenses, NEW_NOTICE);
        fs::write(licenses.join(EXTRA_FILE), EXTRA_CONTENT).unwrap();

        restore_backup(&backup, &exe).unwrap();

        assert_eq!(fs::read_to_string(&exe).unwrap(), OLD_BINARY);
        assert_eq!(licenses.exists(), bundle);
        if bundle {
            assert_eq!(
                fs::read_to_string(licenses.join(LICENSE_NOTICE)).unwrap(),
                OLD_NOTICE
            );
            assert_eq!(
                fs::read_to_string(licenses.join("third-party/nested/LICENSE")).unwrap(),
                OLD_NOTICE
            );
            assert!(!licenses.join(EXTRA_FILE).exists());
        }
        let retained = retained_licenses(&licenses);
        assert_eq!(
            fs::read_to_string(retained.join(LICENSE_NOTICE)).unwrap(),
            NEW_NOTICE
        );
        assert_eq!(
            fs::read_to_string(retained.join(EXTRA_FILE)).unwrap(),
            EXTRA_CONTENT
        );
    }

    #[test]
    fn legacy_rollback_does_not_require_a_license_parent_or_sudo() {
        let (_root, exe, licenses, backup) = installation(false);
        assert!(!needs_sudo(&licenses));
        fs::write(&backup, OLD_BINARY).unwrap();
        fs::write(&exe, NEW_BINARY).unwrap();
        restore_backup(&backup, &exe).unwrap();
        assert_eq!(fs::read_to_string(exe).unwrap(), OLD_BINARY);
        assert!(!licenses.exists());
    }

    #[test]
    fn unpaired_old_backup_cannot_replace_licensed_installation() {
        let (_root, exe, licenses, backup) = installation(true);
        fs::write(&backup, NEW_BINARY).unwrap();
        assert!(restore_backup(&backup, &exe).is_err());
        assert_eq!(fs::read_to_string(exe).unwrap(), OLD_BINARY);
        assert_eq!(
            fs::read_to_string(licenses.join(LICENSE_NOTICE)).unwrap(),
            OLD_NOTICE
        );
    }

    #[test_case(true; "paired_backup")]
    #[test_case(false; "old_binary_only_backup")]
    fn successive_backups_replace_the_complete_snapshot(paired: bool) {
        let (_root, exe, licenses, backup) = installation(true);
        if paired {
            save_snapshot(&exe, &backup).unwrap();
        } else {
            fs::write(&backup, OLD_BINARY).unwrap();
        }
        fs::write(&exe, NEW_BINARY).unwrap();
        write_bundle(&licenses, NEW_NOTICE);
        save_snapshot(&exe, &backup).unwrap();
        assert_eq!(
            fs::read_to_string(backup.join(BACKUP_BINARY)).unwrap(),
            NEW_BINARY
        );
        assert_eq!(
            fs::read_to_string(backup.join(BACKUP_LICENSES).join(LICENSE_NOTICE)).unwrap(),
            NEW_NOTICE
        );
    }

    #[test_case(LICENSE_MANIFEST; "missing_manifest")]
    #[test_case(LICENSE_NOTICE; "missing_notice")]
    #[test_case(LICENSE_ATTRIBUTION; "missing_attribution")]
    fn incomplete_bundle_does_not_replace_previous_backup(missing: &str) {
        let (_root, exe, licenses, backup) = installation(true);
        save_snapshot(&exe, &backup).unwrap();
        fs::write(&exe, NEW_BINARY).unwrap();
        fs::remove_file(licenses.join(missing)).unwrap();
        assert!(save_snapshot(&exe, &backup).is_err());
        assert_eq!(
            fs::read_to_string(backup.join(BACKUP_BINARY)).unwrap(),
            OLD_BINARY
        );
    }

    #[test]
    fn unrelated_backup_directory_is_not_overwritten() {
        let (_root, exe, _licenses, backup) = installation(false);
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join(EXTRA_FILE), EXTRA_CONTENT).unwrap();
        assert!(save_snapshot(&exe, &backup).is_err());
        assert_eq!(
            fs::read_to_string(backup.join(EXTRA_FILE)).unwrap(),
            EXTRA_CONTENT
        );
    }

    #[test_case(true; "replacement_bundle")]
    #[test_case(false; "legacy_removal")]
    fn binary_install_failure_restores_current_bundle(bundle: bool) {
        let (root, exe, licenses, _backup) = installation(true);
        let binary_stage = root.path().join("binary-stage");
        let license_stage = root.path().join("license-stage");
        fs::create_dir(&binary_stage).unwrap();
        fs::create_dir(&license_stage).unwrap();
        if bundle {
            write_bundle(&license_stage.join("next"), NEW_NOTICE);
        }
        assert!(replace_installation(&binary_stage, &license_stage, &exe, &licenses).is_err());
        assert_eq!(fs::read_to_string(exe).unwrap(), OLD_BINARY);
        assert_eq!(
            fs::read_to_string(licenses.join(LICENSE_NOTICE)).unwrap(),
            OLD_NOTICE
        );
    }

    #[cfg(unix)]
    #[test_case("backup"; "backup_symlink")]
    #[test_case("licenses"; "license_directory_symlink")]
    #[test_case("nested"; "nested_license_symlink")]
    #[test_case("ancestor"; "license_parent_symlink")]
    fn symlinks_are_rejected_without_touching_the_target(location: &str) {
        let (root, exe, licenses, backup) = installation(true);
        let target = root.path().join(EXTRA_FILE);
        fs::write(&target, EXTRA_CONTENT).unwrap();
        let link = match location {
            "backup" => backup.clone(),
            "licenses" => {
                fs::remove_dir_all(&licenses).unwrap();
                licenses.clone()
            }
            "ancestor" => {
                let parent = licenses.parent().unwrap();
                fs::remove_dir_all(parent).unwrap();
                parent.to_path_buf()
            }
            _ => licenses.join(EXTRA_FILE),
        };
        symlink(&target, link).unwrap();
        assert!(save_snapshot(&exe, &backup).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), EXTRA_CONTENT);
    }

    #[test_case("missing"; "missing_snapshot_bundle")]
    #[test_case("extra"; "unrecognized_snapshot_file")]
    #[test_case("conflicting"; "conflicting_legacy_marker")]
    fn invalid_snapshot_never_changes_current_installation(damage: &str) {
        let (_root, exe, licenses, backup) = installation(true);
        save_snapshot(&exe, &backup).unwrap();
        match damage {
            "missing" => fs::remove_dir_all(backup.join(BACKUP_LICENSES)).unwrap(),
            "extra" => fs::write(backup.join(EXTRA_FILE), EXTRA_CONTENT).unwrap(),
            _ => fs::write(backup.join(LEGACY_MARKER), LEGACY_CONTENT).unwrap(),
        }
        fs::write(&exe, NEW_BINARY).unwrap();
        write_bundle(&licenses, NEW_NOTICE);
        assert!(restore_backup(&backup, &exe).is_err());
        assert_eq!(fs::read_to_string(exe).unwrap(), NEW_BINARY);
        assert_eq!(
            fs::read_to_string(licenses.join(LICENSE_NOTICE)).unwrap(),
            NEW_NOTICE
        );
    }

    #[cfg(unix)]
    #[test_case(true; "snapshot_symlink")]
    #[test_case(false; "destination_symlink")]
    fn rollback_rejects_license_symlinks(snapshot: bool) {
        let (root, exe, licenses, backup) = installation(true);
        save_snapshot(&exe, &backup).unwrap();
        let target = root.path().join(EXTRA_FILE);
        fs::write(&target, EXTRA_CONTENT).unwrap();
        let link = if snapshot {
            backup.join(BACKUP_LICENSES).join(EXTRA_FILE)
        } else {
            licenses.join(EXTRA_FILE)
        };
        symlink(&target, link).unwrap();
        assert!(restore_backup(&backup, &exe).is_err());
        assert_eq!(fs::read_to_string(exe).unwrap(), OLD_BINARY);
        assert_eq!(fs::read_to_string(target).unwrap(), EXTRA_CONTENT);
    }

    #[cfg(unix)]
    #[test_case(true; "bundle_rename_failure")]
    #[test_case(false; "legacy_rename_failure")]
    fn privileged_script_recovers_when_binary_rename_fails(bundle: bool) {
        let (_root, exe, licenses, backup) = installation(bundle);
        save_snapshot(&exe, &backup).unwrap();
        fs::write(&exe, NEW_BINARY).unwrap();
        write_bundle(&licenses, NEW_NOTICE);
        let saved = snapshot_licenses(&backup).unwrap();
        let script = format!("{FAIL_BINARY_RENAME}\n{RESTORE_SCRIPT}");
        let output = Command::new("sh")
            .args(["-c", &script, "caudra-restore-test"])
            .arg(backup.join(BACKUP_BINARY))
            .arg(saved.as_deref().unwrap_or_else(|| Path::new("")))
            .arg(&exe)
            .arg(&licenses)
            .env("FAIL_DESTINATION", &exe)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(RENAME_FAILURE_STATUS));
        assert_eq!(fs::read_to_string(exe).unwrap(), NEW_BINARY);
        assert_eq!(
            fs::read_to_string(licenses.join(LICENSE_NOTICE)).unwrap(),
            NEW_NOTICE
        );
    }

    #[cfg(unix)]
    #[test_case(true; "sudo_script_bundle")]
    #[test_case(false; "sudo_script_legacy")]
    fn privileged_script_restores_the_same_pair_without_sudo(bundle: bool) {
        let (_root, exe, licenses, backup) = installation(bundle);
        fs::set_permissions(&exe, fs::Permissions::from_mode(INSTALLED_MODE)).unwrap();
        save_snapshot(&exe, &backup).unwrap();
        fs::set_permissions(
            backup.join(BACKUP_BINARY),
            fs::Permissions::from_mode(SNAPSHOT_MODE),
        )
        .unwrap();
        fs::write(&exe, NEW_BINARY).unwrap();
        let installed_metadata = fs::metadata(&exe).unwrap();
        write_bundle(&licenses, NEW_NOTICE);
        let saved = snapshot_licenses(&backup).unwrap();
        let status = Command::new("sh")
            .args(["-c", RESTORE_SCRIPT, "caudra-restore-test"])
            .arg(backup.join(BACKUP_BINARY))
            .arg(saved.as_deref().unwrap_or_else(|| Path::new("")))
            .arg(&exe)
            .arg(&licenses)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read_to_string(&exe).unwrap(), OLD_BINARY);
        let restored_metadata = fs::metadata(&exe).unwrap();
        assert_eq!(restored_metadata.mode() & PERMISSION_MASK, INSTALLED_MODE);
        assert_eq!(restored_metadata.uid(), installed_metadata.uid());
        assert_eq!(restored_metadata.gid(), installed_metadata.gid());
        assert_eq!(licenses.exists(), bundle);
        if bundle {
            assert_eq!(
                fs::read_to_string(licenses.join(LICENSE_NOTICE)).unwrap(),
                OLD_NOTICE
            );
        }
        assert_eq!(
            fs::read_to_string(retained_licenses(&licenses).join(LICENSE_NOTICE)).unwrap(),
            NEW_NOTICE
        );
    }
}
