//! The private `MSB_HOME` that holds microsandbox's database, images, and VM state, under
//! Caudra's data directory. The user never manages it; Caudra's own records are the truth.

use std::env;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use microsandbox_runtime::ipc::CANONICAL_SOCKET_HASH_BYTES;
use microsandbox_utils::RUN_SUBDIR;
use thiserror::Error;

pub const MSB_HOME_ENV: &str = "MSB_HOME";
const HOME_DIR: &str = "msb";
/// `sockaddr_un.sun_path` on Linux. A socket path must leave room for its NUL terminator.
const SUN_PATH_CAPACITY: usize = 108;
/// The longest socket path microsandbox 0.8.5 derives from its home:
/// `<home>/run/sandboxes/<hex hash of the sandbox name>/control.sock`
/// (`RuntimeSocketPaths::new` in microsandbox-runtime's `client/ipc.rs`).
const RUN_SOCKETS_DIR: &str = "sandboxes";
const CONTROL_SOCKET: &str = "control.sock";
const DERIVED_SOCKET_SUFFIX: usize = 1
    + RUN_SUBDIR.len()
    + 1
    + RUN_SOCKETS_DIR.len()
    + 1
    + 2 * CANONICAL_SOCKET_HASH_BYTES
    + 1
    + CONTROL_SOCKET.len();
/// The longest canonical home whose sockets still bind.
pub const MAX_HOME_BYTES: usize = SUN_PATH_CAPACITY - 1 - DERIVED_SOCKET_SUFFIX;

#[derive(Debug, Error)]
pub enum HomeError {
    #[error("Caudra's data directory is unavailable: {0}")]
    DataDir(#[source] io::Error),
    #[error("cannot create the computers directory {}: {source}", path.display())]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "the computers directory {} is {length} bytes long, but computers need one of at most \
         {MAX_HOME_BYTES} bytes, because the VM sockets inside it must fit a Unix socket path. \
         Point XDG_DATA_HOME at a shorter directory",
        path.display()
    )]
    TooLong { path: PathBuf, length: usize },
}

/// Creates `<data dir>/msb` and returns its canonical path, refusing one too long for the
/// sockets microsandbox derives from it.
pub fn resolve() -> Result<PathBuf, HomeError> {
    let path = caudra_storage::paths::data_dir()
        .map_err(HomeError::DataDir)?
        .join(HOME_DIR);
    let path = caudra_storage::paths::ensure_private_dir(&path)
        .and_then(|path| path.canonicalize())
        .map_err(|source| HomeError::Create { path, source })?;
    check_length(path)
}

/// Resolves the home and sets `MSB_HOME`, which the SDK and every VMM it starts read.
///
/// # Safety
///
/// Writes the process environment, so no other thread may be running. Every process Caudra
/// starts afterwards inherits the variable, so call it only in a process that runs computers.
#[allow(unsafe_code)]
pub unsafe fn export() -> Result<PathBuf, HomeError> {
    let home = resolve()?;
    // SAFETY: the caller guarantees that no other thread is running.
    unsafe { env::set_var(MSB_HOME_ENV, &home) };
    Ok(home)
}

fn check_length(path: PathBuf) -> Result<PathBuf, HomeError> {
    let length = path.as_os_str().as_bytes().len();
    if length > MAX_HOME_BYTES {
        return Err(HomeError::TooLong { path, length });
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use microsandbox_runtime::ipc::{canonical_agent_endpoint, validate_socket_pair};
    use microsandbox_utils::RUN_SUBDIR;
    use test_case::test_case;

    use super::{HomeError, MAX_HOME_BYTES, check_length};

    const SANDBOX_NAME: &str = "computer";

    fn home_of_length(length: usize) -> PathBuf {
        PathBuf::from(format!("/{}", "h".repeat(length - 1)))
    }

    #[test_case(MAX_HOME_BYTES, true; "the longest home binds")]
    #[test_case(MAX_HOME_BYTES + 1, false; "one byte more does not")]
    fn max_home_bytes_matches_microsandbox_socket_paths(length: usize, fits: bool) {
        let endpoint =
            canonical_agent_endpoint(&home_of_length(length).join(RUN_SUBDIR), SANDBOX_NAME);
        assert_eq!(validate_socket_pair(&endpoint).is_ok(), fits);
    }

    #[test_case(MAX_HOME_BYTES, true; "at the limit")]
    #[test_case(MAX_HOME_BYTES + 1, false; "past the limit")]
    fn check_length_refuses_a_home_too_long_for_its_sockets(length: usize, accepted: bool) {
        let home = home_of_length(length);
        match check_length(home.clone()) {
            Ok(checked) => {
                assert!(accepted);
                assert_eq!(checked, home);
            }
            Err(HomeError::TooLong {
                path,
                length: reported,
            }) => {
                assert!(!accepted);
                assert_eq!(path, home);
                assert_eq!(reported, length);
            }
            Err(error) => panic!("unexpected error: {error}"),
        }
    }
}
