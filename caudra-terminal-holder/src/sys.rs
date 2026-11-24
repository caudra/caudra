//! The libc calls the holder and zygote make, each behind a safe function.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::ptr;
use std::time::Duration;

use libc::{c_int, pid_t, uid_t};

use crate::protocol::Size;

const DEV_NULL: &str = "/dev/null";
const STANDARD_FDS: [RawFd; 3] = [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO];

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

/// In a child between fork and exec: starts a session whose controlling
/// terminal is stdin, and restores the signals the holder ignores, which a
/// shell could not undo.
pub(crate) fn become_terminal_session() -> io::Result<()> {
    // SAFETY: signal, setsid and ioctl are async-signal-safe.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_DFL);
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        check(libc::setsid())?;
        check(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0))?;
    }
    Ok(())
}

/// The process group in the terminal's foreground.
pub(crate) fn foreground_group(master: &File) -> Option<pid_t> {
    // SAFETY: tcgetpgrp reads the master's foreground group.
    let group = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    (group > 0).then_some(group)
}

pub(crate) fn signal_group(group: pid_t, signal: c_int) {
    // SAFETY: sends a signal to a process group; a gone group is ESRCH.
    unsafe { libc::killpg(group, signal) };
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
