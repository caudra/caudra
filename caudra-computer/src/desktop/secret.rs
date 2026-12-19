//! The password a desktop's VNC server asks for: random per computer, kept in an owner-only file
//! under Caudra's data directory, and handed to the guest as a file so it never shows in the
//! database, a command line, or a log.

use std::fs::{File, remove_file};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use caudra_storage::id::ComputerId;
use thiserror::Error;
use zeroize::Zeroizing;

const DESKTOPS_DIR: &str = "computer-desktops";
/// VNC authentication reads only the first eight bytes of a password.
const PASSWORD_LENGTH: usize = 8;
const PASSWORD_MODE: u32 = 0o600;
/// The most of a password file read, room for the password and a line ending, so the buffer never
/// grows and leaves a copy behind.
const MAX_PASSWORD_FILE_BYTES: usize = 2 * PASSWORD_LENGTH;
const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
/// The largest multiple of the alphabet's length a byte holds, so every character is as likely.
const UNBIASED_BELOW: u8 = (u8::MAX as usize / ALPHABET.len() * ALPHABET.len()) as u8;

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("Caudra's data directory is unavailable: {0}")]
    DataDir(#[source] io::Error),
    #[error("cannot create the desktop passwords directory {}: {source}", path.display())]
    Directory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the system has no randomness for a desktop password: {0}")]
    Random(getrandom::Error),
    #[error("cannot write the desktop password {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: caudra_storage::StorageError,
    },
}

/// Where desktop passwords live under Caudra's data directory.
pub fn directory() -> Result<PathBuf, SecretError> {
    Ok(caudra_storage::paths::data_dir()
        .map_err(SecretError::DataDir)?
        .join(DESKTOPS_DIR))
}

/// Where the password of `computer`'s desktop lives in `directory`, which is made owner-only.
pub fn password_path(directory: &Path, computer: ComputerId) -> Result<PathBuf, SecretError> {
    let directory = caudra_storage::paths::ensure_private_dir(directory).map_err(|source| {
        SecretError::Directory {
            path: directory.to_owned(),
            source,
        }
    })?;
    Ok(directory.join(computer.to_string()))
}

/// Writes a new random password for `computer`'s desktop and returns its file.
pub fn create(directory: &Path, computer: ComputerId) -> Result<PathBuf, SecretError> {
    create_at(password_path(directory, computer)?)
}

pub(crate) fn create_at(path: PathBuf) -> Result<PathBuf, SecretError> {
    caudra_storage::atomic_write_permissions(&path, &generate()?, PASSWORD_MODE).map_err(
        |source| SecretError::Write {
            path: path.clone(),
            source,
        },
    )?;
    Ok(path)
}

/// The password in `path`, wiped from memory once dropped.
pub fn read(path: &Path) -> io::Result<Zeroizing<String>> {
    let mut password = Zeroizing::new(String::with_capacity(MAX_PASSWORD_FILE_BYTES));
    File::open(path)?
        .take(MAX_PASSWORD_FILE_BYTES as u64)
        .read_to_string(&mut password)?;
    Ok(password)
}

/// Forgets `computer`'s password, which is gone already when its desktop never had one.
pub fn remove(directory: &Path, computer: ComputerId) -> Result<(), SecretError> {
    remove_at(password_path(directory, computer)?)
}

pub(crate) fn remove_at(path: PathBuf) -> Result<(), SecretError> {
    match remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(SecretError::Write {
            path,
            source: error.into(),
        }),
        _ => Ok(()),
    }
}

fn generate() -> Result<Vec<u8>, SecretError> {
    let mut password = Vec::with_capacity(PASSWORD_LENGTH);
    let mut random = [0u8; PASSWORD_LENGTH * 2];
    while password.len() < PASSWORD_LENGTH {
        getrandom::fill(&mut random).map_err(SecretError::Random)?;
        password.extend(
            random
                .iter()
                .filter(|&&byte| byte < UNBIASED_BELOW)
                .map(|&byte| ALPHABET[usize::from(byte) % ALPHABET.len()])
                .take(PASSWORD_LENGTH - password.len()),
        );
    }
    Ok(password)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use caudra_storage::id::ComputerId;
    use tempfile::TempDir;

    use super::{ALPHABET, PASSWORD_LENGTH, PASSWORD_MODE, create, read, remove};

    const MODE_BITS: u32 = 0o777;
    const PASSWORDS: &str = "passwords";

    #[test]
    fn a_password_is_random_owner_only_and_removable() {
        let root = TempDir::new().unwrap();
        let directory = root.path().join(PASSWORDS);
        let computer = ComputerId::generate();

        let path = create(&directory, computer).unwrap();
        let password = read(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & MODE_BITS;
        let other = read(&create(&directory, ComputerId::generate()).unwrap()).unwrap();
        remove(&directory, computer).unwrap();

        assert_eq!(password.len(), PASSWORD_LENGTH);
        assert!(password.bytes().all(|byte| ALPHABET.contains(&byte)));
        assert_ne!(*password, *other);
        assert_eq!(mode, PASSWORD_MODE);
        assert!(!path.exists());
        remove(&directory, computer).unwrap();
    }
}
