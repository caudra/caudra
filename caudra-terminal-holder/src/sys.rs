//! The libc calls the holder and zygote make, each behind a safe function.

use std::ffi::{CStr, CString, OsString};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::mem;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
#[cfg(target_os = "linux")]
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;
#[cfg(target_os = "linux")]
use std::process::ExitStatus;
use std::ptr;
use std::time::Duration;

use libc::{c_int, pid_t, uid_t};

use crate::protocol::Size;

const DEV_NULL: &str = "/dev/null";
const STANDARD_FDS: [RawFd; 3] = [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO];
const FIRST_INHERITED_FD: RawFd = libc::STDERR_FILENO + 1;
/// Descriptors closed one by one where the limit says none: Linux's
/// default hard limit.
const FALLBACK_OPEN_MAX: RawFd = 1 << 20;
/// Where a wait status keeps the exit code.
#[cfg(target_os = "linux")]
const EXIT_CODE_SHIFT: c_int = 8;
#[cfg(target_os = "linux")]
const CORE_DUMPED: c_int = 0x80;

pub(crate) fn check(result: c_int) -> io::Result<c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// Forks this process: `None` in the child, the child's pid in the parent.
/// Call it only from a single-threaded process.
pub(crate) fn fork() -> io::Result<Option<pid_t>> {
    // SAFETY: callers are single-threaded, so the child inherits no lock
    // another thread held.
    let pid = check(unsafe { libc::fork() })?;
    Ok((pid != 0).then_some(pid))
}

/// Ends a forked child without the exit handlers of the process it was
/// forked from.
pub(crate) fn exit_now(code: c_int) -> ! {
    // SAFETY: `_exit` ends the process without running anything else.
    unsafe { libc::_exit(code) }
}

/// Waits for a child, ignoring its status.
pub(crate) fn reap(pid: pid_t) {
    let mut status = 0;
    // SAFETY: waits for this process's own child.
    while unsafe { libc::waitpid(pid, &mut status, 0) } == -1
        && io::Error::last_os_error().kind() == ErrorKind::Interrupted
    {}
}

/// Leaves the caller's session and process group, ignoring the hangup the
/// old terminal sends when it closes and the broken pipe of a client that
/// left.
pub(crate) fn detach_session() -> io::Result<()> {
    // SAFETY: setting a signal's disposition to ignore is always sound.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    // SAFETY: setsid takes no arguments; a forked child is no group leader.
    check(unsafe { libc::setsid() }).map(drop)
}

/// Points stdin, stdout and stderr at /dev/null.
pub(crate) fn redirect_standard_to_null() -> io::Result<()> {
    let null = File::options().read(true).write(true).open(DEV_NULL)?;
    for fd in STANDARD_FDS {
        // SAFETY: replaces a standard descriptor with one this process owns.
        check(unsafe { libc::dup2(null.as_raw_fd(), fd) })?;
    }
    Ok(())
}

/// Closes every descriptor past stderr but `keep`, so none a process was
/// started with stays open in the holders and shells it starts.
/// Call it only before this process opened descriptors of its own.
pub(crate) fn close_inherited(keep: Option<RawFd>) {
    match keep.filter(|keep| *keep >= FIRST_INHERITED_FD) {
        Some(keep) => {
            close_between(FIRST_INHERITED_FD, keep - 1);
            close_between(keep + 1, RawFd::MAX);
        }
        None => close_between(FIRST_INHERITED_FD, RawFd::MAX),
    }
}

fn close_between(first: RawFd, last: RawFd) {
    if first > last || close_range(first, last) {
        return;
    }
    for fd in first..=last.min(open_max()) {
        // SAFETY: closes a descriptor no safe wrapper of this process
        // owns: it was inherited, or is closed already.
        unsafe { libc::close(fd) };
    }
}

#[cfg(target_os = "linux")]
fn close_range(first: RawFd, last: RawFd) -> bool {
    // SAFETY: close_range closes the descriptors in the range, none of
    // which a safe wrapper of this process owns.
    unsafe { libc::syscall(libc::SYS_close_range, first as u32, last as u32, 0) == 0 }
}

#[cfg(not(target_os = "linux"))]
fn close_range(_: RawFd, _: RawFd) -> bool {
    false
}

fn open_max() -> RawFd {
    // SAFETY: sysconf only reads a limit.
    let limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    RawFd::try_from(limit)
        .ok()
        .filter(|limit| *limit > 0)
        .map_or(FALLBACK_OPEN_MAX, |limit| limit.min(FALLBACK_OPEN_MAX))
}

/// Waits up to `timeout` until `fd` has something to read or reached its
/// end, and says whether it did.
pub(crate) fn wait_readable(fd: impl AsFd, timeout: Duration) -> io::Result<bool> {
    let mut polled = libc::pollfd {
        fd: fd.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = c_int::try_from(timeout.as_millis()).unwrap_or(c_int::MAX);
    loop {
        // SAFETY: poll reads and writes the one pollfd above.
        match check(unsafe { libc::poll(&mut polled, 1, millis) }) {
            Ok(ready) => return Ok(ready > 0),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Whether `path` names a file this process may execute.
pub(crate) fn executable(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: access reads the NUL-terminated path above.
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

/// The user's login shell in the password database. Call it only from a
/// single-threaded process, as getpwuid returns a static buffer.
pub(crate) fn login_shell() -> Option<OsString> {
    // SAFETY: getuid cannot fail, and getpwuid returns null or an entry
    // that stays valid until the next call, which no other thread makes.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_shell.is_null() {
            return None;
        }
        let shell = CStr::from_ptr((*entry).pw_shell).to_bytes();
        (!shell.is_empty()).then(|| OsString::from_vec(shell.to_vec()))
    }
}

/// The session `pid` is in, or `None` once it is gone.
pub(crate) fn session_of(pid: pid_t) -> Option<pid_t> {
    // SAFETY: getsid only reads a process's session id.
    let session = unsafe { libc::getsid(pid) };
    (session >= 0).then_some(session)
}

/// Sends `signal` to `pid`; one that already exited makes it fail with
/// ESRCH, which is ignored.
pub(crate) fn signal_process(pid: pid_t, signal: c_int) {
    // SAFETY: kill only sends a signal.
    unsafe { libc::kill(pid, signal) };
}

/// The status of child `pid` once it exited, which leaves it unreaped, so
/// its process id, which names its session, is no other process's.
#[cfg(target_os = "linux")]
pub(crate) fn exited_unreaped(pid: pid_t) -> io::Result<Option<ExitStatus>> {
    // SAFETY: an all-zero siginfo_t is valid, and reads as no child.
    let mut info: libc::siginfo_t = unsafe { mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: waitid fills the siginfo_t above for this process's child.
    match check(unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, options) }) {
        Err(error) if error.kind() == ErrorKind::Interrupted => return Ok(None),
        result => drop(result?),
    }
    // SAFETY: waitid filled the fields of a child's state change, or left
    // the info zero.
    let (child, status) = unsafe { (info.si_pid(), info.si_status()) };
    if child == 0 {
        return Ok(None);
    }
    let raw = match info.si_code {
        libc::CLD_EXITED => status << EXIT_CODE_SHIFT,
        libc::CLD_DUMPED => status | CORE_DUMPED,
        _ => status,
    };
    Ok(Some(ExitStatus::from_raw(raw)))
}

/// Every process id on the machine.
#[cfg(target_os = "macos")]
pub(crate) fn all_pids() -> io::Result<Vec<pid_t>> {
    /// Room for processes that start between counting and listing.
    const MORE_PROCESSES: usize = 64;
    // SAFETY: a null buffer asks only for the number of processes.
    let count = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
    let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
    let mut pids: Vec<pid_t> = vec![0; count + MORE_PROCESSES];
    let bytes = c_int::try_from(pids.len() * size_of::<pid_t>()).unwrap_or(c_int::MAX);
    // SAFETY: the buffer holds `bytes` bytes of process ids.
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(usize::try_from(listed).map_err(|_| io::Error::last_os_error())?);
    Ok(pids)
}

/// Whether `pid` is a zombie, or could not be read.
#[cfg(target_os = "macos")]
pub(crate) fn zombie(pid: pid_t) -> bool {
    // SAFETY: proc_bsdshortinfo is plain integers, for which zero is valid.
    let mut info: libc::proc_bsdshortinfo = unsafe { mem::zeroed() };
    let size = c_int::try_from(size_of::<libc::proc_bsdshortinfo>()).unwrap_or_default();
    // SAFETY: the buffer is one proc_bsdshortinfo of `size` bytes.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    read != size || info.pbsi_status == libc::SZOMB
}

pub(crate) fn effective_uid() -> uid_t {
    // SAFETY: geteuid cannot fail.
    unsafe { libc::geteuid() }
}

/// A pseudo terminal: the master (close-on-exec, non-blocking) and the slave.
pub(crate) fn open_pty(size: &Size) -> io::Result<(File, OwnedFd)> {
    // SAFETY: posix_openpt returns a new descriptor this process owns.
    let master =
        unsafe { OwnedFd::from_raw_fd(check(libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY))?) };
    let fd = master.as_raw_fd();
    // SAFETY: fcntl, grantpt and unlockpt on the descriptor opened above.
    unsafe {
        check(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
        let flags = check(libc::fcntl(fd, libc::F_GETFL))?;
        check(libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK))?;
        check(libc::grantpt(fd))?;
        check(libc::unlockpt(fd))?;
    }
    // SAFETY: the holder is single-threaded, so ptsname's static buffer is
    // read before anything overwrites it.
    let name = unsafe { libc::ptsname(fd) };
    if name.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: opens the NUL-terminated path ptsname returned.
    let slave = unsafe {
        OwnedFd::from_raw_fd(check(libc::open(
            name,
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        ))?)
    };
    let master = File::from(master);
    resize(&master, size)?;
    Ok((master, slave))
}

pub(crate) fn resize(master: &File, size: &Size) -> io::Result<()> {
    let window = libc::winsize {
        ws_row: size.rows,
        ws_col: size.cols,
        ws_xpixel: size.pixel_width,
        ws_ypixel: size.pixel_height,
    };
    // SAFETY: TIOCSWINSZ reads one winsize.
    check(unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &window) }).map(drop)
}

/// Has `command` start a session of its own whose controlling terminal is
/// its stdin.
pub(crate) fn in_a_terminal_session(command: &mut Command) -> &mut Command {
    // SAFETY: `become_terminal_session` makes only async-signal-safe calls.
    unsafe { command.pre_exec(become_terminal_session) }
}

/// In a child between fork and exec: starts a session whose controlling
/// terminal is stdin, and restores the signals the holder ignores, which a
/// shell could not undo.
fn become_terminal_session() -> io::Result<()> {
    // SAFETY: signal, setsid and ioctl are async-signal-safe.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_DFL);
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        check(libc::setsid())?;
        check(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0))?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<uid_t> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED fills one ucred.
    check(unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &mut length,
        )
    })?;
    Ok(credentials.uid)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<uid_t> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: getpeereid fills two ids.
    check(unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) })?;
    Ok(uid)
}

/// The descriptors a `select` waits on, and after it those that are ready.
#[derive(Default)]
pub(crate) struct Interest {
    read: Vec<RawFd>,
    write: Vec<RawFd>,
    readable: Vec<RawFd>,
    writable: Vec<RawFd>,
}

impl Interest {
    pub(crate) fn read(&mut self, fd: &impl AsRawFd) {
        self.read.push(fd.as_raw_fd());
    }

    pub(crate) fn write(&mut self, fd: &impl AsRawFd) {
        self.write.push(fd.as_raw_fd());
    }

    pub(crate) fn readable(&self, fd: &impl AsRawFd) -> bool {
        self.readable.contains(&fd.as_raw_fd())
    }

    pub(crate) fn writable(&self, fd: &impl AsRawFd) -> bool {
        self.writable.contains(&fd.as_raw_fd())
    }

    /// `select(2)`, not `poll(2)`, which macOS does not support on pseudo
    /// terminals. An interrupted wait reports nothing ready.
    pub(crate) fn wait(&mut self, timeout: Duration) -> io::Result<()> {
        self.readable.clear();
        self.writable.clear();
        let highest = self
            .read
            .iter()
            .chain(&self.write)
            .copied()
            .max()
            .unwrap_or(-1);
        if highest >= libc::FD_SETSIZE as RawFd {
            return Err(io::Error::other(format!(
                "descriptor {highest} is past what select can wait on"
            )));
        }
        // SAFETY: an all-zero fd_set is an empty one.
        let (mut read_set, mut write_set): (libc::fd_set, libc::fd_set) =
            unsafe { (mem::zeroed(), mem::zeroed()) };
        // SAFETY: every descriptor is below FD_SETSIZE, checked above.
        unsafe {
            for fd in &self.read {
                libc::FD_SET(*fd, &mut read_set);
            }
            for fd in &self.write {
                libc::FD_SET(*fd, &mut write_set);
            }
        }
        let mut timeout = libc::timeval {
            tv_sec: timeout.as_secs() as _,
            tv_usec: timeout.subsec_micros() as _,
        };
        // SAFETY: select reads and writes the two sets and the timeout above.
        let result = unsafe {
            libc::select(
                highest + 1,
                &mut read_set,
                &mut write_set,
                ptr::null_mut(),
                &mut timeout,
            )
        };
        match check(result) {
            Err(error) if error.kind() == ErrorKind::Interrupted => return Ok(()),
            result => drop(result?),
        }
        // SAFETY: FD_ISSET reads the sets select filled.
        unsafe {
            self.readable.extend(
                self.read
                    .iter()
                    .filter(|fd| libc::FD_ISSET(**fd, &read_set)),
            );
            self.writable.extend(
                self.write
                    .iter()
                    .filter(|fd| libc::FD_ISSET(**fd, &write_set)),
            );
        }
        Ok(())
    }
}
