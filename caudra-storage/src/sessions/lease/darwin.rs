use std::fs::File;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::{process, ptr};

use libc::{F_GETLK, F_RDLCK, F_SETLK, F_WRLCK, PROC_PIDTBSDINFO, SEEK_SET, flock, proc_bsdinfo};
use tempfile::NamedTempFile;

use crate::id::SessionId;
use crate::{StateClass, StateDir, try_shared_state_lock};

use super::{READER_LOCK_WITHIN, active_lease_name, catalog_within, is_leased_here, lock_held};

const MICROS_PER_SECOND: u64 = 1_000_000;
const PEER_SUFFIX: &str = ".peer";

pub(super) fn peer_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(PEER_SUFFIX);
    PathBuf::from(name)
}

fn record_lock(file: &File, command: i32) -> io::Result<flock> {
    let mut lock = flock {
        l_start: 0,
        l_len: 0,
        l_pid: 0,
        l_type: if command == F_SETLK { F_WRLCK } else { F_RDLCK },
        l_whence: SEEK_SET as i16,
    };
    if unsafe { libc::fcntl(file.as_raw_fd(), command, &mut lock) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(lock)
}

pub(super) fn claim(path: &Path) -> io::Result<File> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let proof = NamedTempFile::new_in(parent)?;
    record_lock(proof.as_file(), F_SETLK)?;
    Ok(proof.persist(peer_path(path))?)
}

pub fn holds_session_lease(state_dir: &StateDir, id: SessionId, pid: u32) -> io::Result<bool> {
    let root = state_dir.for_class(StateClass::Persistent);
    let _catalog = catalog_within(root.path(), READER_LOCK_WITHIN, try_shared_state_lock)
        .map_err(io::Error::other)?;
    if is_leased_here(&root, id) {
        return Ok(pid == process::id());
    }
    let lease = root.path().join(active_lease_name(id));
    if !lock_held(&lease).map_err(io::Error::other)? {
        return Ok(false);
    }
    let proof = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(peer_path(&lease))?;
    if !proof.metadata()?.is_file() {
        return Ok(false);
    }
    let lock = record_lock(&proof, F_GETLK)?;
    Ok(lock.l_type == F_WRLCK
        && lock.l_start == 0
        && lock.l_len == 0
        && u32::try_from(lock.l_pid) == Ok(pid))
}

pub fn process_started(pid: u32) -> io::Result<u64> {
    let pid = i32::try_from(pid).map_err(io::Error::other)?;
    let mut info: proc_bsdinfo = unsafe { zeroed() };
    let size = size_of::<proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            PROC_PIDTBSDINFO,
            0,
            ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    if read != size || info.pbi_pid != pid as u32 {
        return Err(io::Error::other(
            "cannot identify the process on the control socket",
        ));
    }
    Ok(info.pbi_start_tvsec * MICROS_PER_SECOND + info.pbi_start_tvusec)
}
