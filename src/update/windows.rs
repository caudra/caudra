use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use caudra_storage::durable_rename_noreplace;
use caudra_storage::id::OperationId;
use tempfile::tempdir;
use zip::ZipArchive;

use super::{
    BACKUP_LICENSES, BUNDLE_FILE_BYTES, BUNDLE_MANIFEST_BYTES, COMPACT_FILES, LICENSE_MANIFEST,
    check_bundle, check_path, license_path, read_bundle_manifest, restore_files, save_snapshot,
};

const BINARY: &str = "caudra.exe";
const OLD_IMAGES: &str = "caudra-old";
const LOCK: &str = "update-lock";
const INVALID_ARCHIVE: &str = "invalid Windows release archive";
const INVALID_TARGET: &str = "license bundle does not match the Windows release target";
const ERROR_INVALID_FUNCTION: i32 = 1;
const ERROR_NOT_SUPPORTED: i32 = 50;
const ERROR_INVALID_PARAMETER: i32 = 87;

fn lock(path: &Path) -> io::Result<File> {
    let path = path.with_added_extension(LOCK);
    check_path(&path)?;
    File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
}

pub(super) fn lock_installation(exe: &Path, backup: &Path) -> io::Result<[File; 2]> {
    Ok([lock(exe)?, lock(backup)?])
}

pub(super) fn install(archive: &Path, target: &str, exe: &Path, backup: &Path) -> io::Result<()> {
    let payload = tempdir()?;
    let licenses = payload.path().join(BACKUP_LICENSES);
    fs::create_dir(&licenses)?;
    let binary = payload.path().join(BINARY);
    let mut zip = ZipArchive::new(File::open(archive)?)?;
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let (path, limit) = match entry.name()?.as_ref() {
            "licenses/" if entry.is_dir() => continue,
            BINARY => (binary.clone(), BUNDLE_FILE_BYTES),
            name => match name.strip_prefix("licenses/") {
                Some(LICENSE_MANIFEST) => (licenses.join(LICENSE_MANIFEST), BUNDLE_MANIFEST_BYTES),
                Some(file) if COMPACT_FILES.contains(&file) => {
                    (licenses.join(file), BUNDLE_FILE_BYTES)
                }
                _ => return Err(io::Error::other(INVALID_ARCHIVE)),
            },
        };
        let size = entry.size();
        if !entry.is_file() || size == 0 || size > limit {
            return Err(io::Error::other(INVALID_ARCHIVE));
        }
        let mut output = File::create_new(path)?;
        if io::copy(&mut entry.take(size + 1), &mut output)? != size {
            return Err(io::Error::other(INVALID_ARCHIVE));
        }
    }
    check_bundle(&licenses)?;
    let manifest = read_bundle_manifest(&licenses)?;
    if manifest.schema_version != 2 || manifest.target.as_deref() != Some(target) {
        return Err(io::Error::other(INVALID_TARGET));
    }
    let mut magic = [0; 2];
    File::open(&binary)?.read_exact(&mut magic)?;
    if &magic != b"MZ" {
        return Err(io::Error::other(INVALID_ARCHIVE));
    }
    let _locks = lock_installation(exe, backup)?;
    save_snapshot(exe, backup)?;
    restore_files(&binary, Some(&licenses), exe, &license_path(exe)?)
}

fn old_image(directory: &Path) -> PathBuf {
    directory.join(format!("{}.old", OperationId::generate()))
}

fn unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED)
    )
}

/// Rust retries an access-denied MoveFileExW with FileRenameInfoEx and POSIX
/// replacement. Keep another link so this never removes the last name of a
/// mapped image. The rollback snapshot is a separate copy on the state volume.
pub(super) fn publish(next: &Path, exe: &Path) -> io::Result<()> {
    File::options().write(true).open(next)?.sync_all()?;
    let directory = exe.with_added_extension(OLD_IMAGES);
    check_path(&directory)?;
    fs::create_dir_all(&directory)?;
    let old = old_image(&directory);
    match fs::hard_link(exe, &old) {
        Ok(()) => match fs::rename(next, exe) {
            Ok(()) => return Ok(()),
            Err(error)
                if unsupported(&error) || error.kind() == io::ErrorKind::PermissionDenied =>
            {
                let _ = fs::remove_file(old);
            }
            Err(error) => return Err(error),
        },
        Err(error) if unsupported(&error) => {}
        Err(error) => return Err(error),
    }
    rename_aside(next, exe, &old_image(&directory))
}

/// On filesystems that refuse POSIX replacement, a crash between the two
/// moves leaves the executable at `old`. Never let staging cleanup remove it.
fn rename_aside(next: &Path, exe: &Path, old: &Path) -> io::Result<()> {
    durable_rename_noreplace(exe, old)?;
    if let Err(error) = durable_rename_noreplace(next, exe) {
        if let Err(recovery) = durable_rename_noreplace(old, exe)
            && fs::hard_link(old, exe).is_err()
        {
            return Err(io::Error::other(format!(
                "{error}; could not restore {}: {recovery}. Previous executable: {}",
                exe.display(),
                old.display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

pub(super) fn cleanup(exe: &Path) {
    let directory = exe.with_added_extension(OLD_IMAGES);
    if !directory.is_dir() || check_path(&directory).is_err() {
        return;
    }
    let Ok(_lock) = lock(exe) else { return };
    if !exe.is_file() {
        return;
    }
    let Ok(entries) = fs::read_dir(&directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "old")
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.parse::<OperationId>().is_ok())
            && check_path(&path).is_ok()
        {
            let _ = fs::remove_file(path);
        }
    }
    let _ = fs::remove_dir(directory);
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;
    use test_case::test_case;

    use super::{OLD_IMAGES, cleanup, lock, old_image, publish, rename_aside};

    const OLD: &[u8] = b"old";
    const NEW: &[u8] = b"new";

    #[test_case(true; "publishes_and_keeps_old_image")]
    #[test_case(false; "failed_move_restores_old_image")]
    fn fallback_recovers_if_second_move_fails(staged: bool) {
        let dir = tempdir().unwrap();
        let exe = dir.path().join("caudra.exe");
        let next = dir.path().join("next");
        let old = old_image(dir.path());
        fs::write(&exe, OLD).unwrap();
        if staged {
            fs::write(&next, NEW).unwrap();
        }
        assert_eq!(rename_aside(&next, &exe, &old).is_ok(), staged);
        assert_eq!(fs::read(exe).unwrap(), if staged { NEW } else { OLD });
        if staged {
            assert_eq!(fs::read(old).unwrap(), OLD);
        } else {
            assert!(!old.exists());
        }
    }

    #[test]
    fn cleanup_preserves_unrelated_files_and_skips_an_active_update() {
        let dir = tempdir().unwrap();
        let exe = dir.path().join("caudra.exe");
        let next = dir.path().join("next");
        fs::write(&exe, OLD).unwrap();
        fs::write(&next, NEW).unwrap();
        let guard = lock(&exe).unwrap();
        publish(&next, &exe).unwrap();
        let images = exe.with_added_extension(OLD_IMAGES);
        let old = fs::read_dir(&images)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let unrelated = images.join("user.old");
        fs::write(&unrelated, OLD).unwrap();
        cleanup(&exe);
        assert_eq!(fs::read(&old).unwrap(), OLD);
        drop(guard);
        cleanup(&exe);
        assert!(!old.exists());
        assert_eq!(fs::read(unrelated).unwrap(), OLD);
        assert_eq!(fs::read(exe).unwrap(), NEW);
    }
}
