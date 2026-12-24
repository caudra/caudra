//! The private microsandbox home that holds its database, images, and VM state, under Caudra's
//! data directory. The user never manages it; Caudra's own records are the truth.

use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;
#[cfg(target_os = "macos")]
use std::sync::LazyLock;

use microsandbox_runtime::ipc::CANONICAL_SOCKET_HASH_BYTES;
use microsandbox_utils::RUN_SUBDIR;
use thiserror::Error;

const HOME_DIR: &str = "msb";
#[cfg(target_os = "macos")]
static HOST: LazyLock<Result<(), &'static str>> = LazyLock::new(check_host);
#[cfg(target_os = "linux")]
const SUN_PATH_CAPACITY: usize = 108;
#[cfg(target_os = "macos")]
const SUN_PATH_CAPACITY: usize = 104;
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
    #[cfg(target_os = "macos")]
    #[error("{0}")]
    Host(&'static str),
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

/// The [`directory`], refusing a host that cannot run computers and a path too long for the
/// sockets microsandbox derives from it.
pub fn resolve() -> Result<PathBuf, HomeError> {
    #[cfg(target_os = "macos")]
    HOST.map_err(HomeError::Host)?;
    check_length(directory()?)
}

/// Creates `<data dir>/msb` and returns its canonical path, for reading files kept there on a
/// host that may not run computers.
pub fn directory() -> Result<PathBuf, HomeError> {
    let path = caudra_storage::paths::data_dir()
        .map_err(HomeError::DataDir)?
        .join(HOME_DIR);
    caudra_storage::paths::ensure_private_dir(&path)
        .and_then(|path| path.canonicalize())
        .map_err(|source| HomeError::Create { path, source })
}

#[cfg(target_os = "macos")]
fn check_host() -> Result<(), &'static str> {
    let host = Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.osproductversion", "kern.hv_support"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .ok_or("cannot check this Mac's virtualization support")?;
    let text = String::from_utf8_lossy(&host.stdout);
    let mut lines = text.lines();
    if lines
        .next()
        .and_then(|line| line.split('.').next())
        .and_then(|major| major.parse::<u32>().ok())
        .is_none_or(|major| major < 14)
    {
        return Err("computers require macOS 14 or later");
    }
    if lines.next() != Some("1") {
        return Err(
            "hardware virtualization is unavailable on this Mac; use a host with Hypervisor.framework support",
        );
    }
    let executable = std::env::current_exe().map_err(|_| "cannot locate the Caudra executable")?;
    let signed = Command::new("/usr/bin/codesign")
        .args(["--display", "--entitlements", "-", "--xml"])
        .arg(executable)
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .contains("<key>com.apple.security.hypervisor</key><true/>")
        });
    if !signed {
        return Err(
            "this Caudra build lacks the hypervisor entitlement; install the Apple Silicon release or rebuild with `make build`",
        );
    }
    Ok(())
}

/// Refuses a home too long for the sockets microsandbox derives from it.
pub fn check_length(path: PathBuf) -> Result<PathBuf, HomeError> {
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
