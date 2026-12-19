//! The keys that drive `caudra serve` or `caudra node` from its terminal.
//! The terminal reads each key as it is typed, without echo, while Ctrl+C
//! still interrupts, and gets its own mode back once the process stops.

use std::io::{self, IsTerminal};
use std::os::fd::OwnedFd;
use std::thread::{self, JoinHandle};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::termios::{self, LocalModes, OptionalActions, SpecialCodeIndex, Termios};

use super::prompt::in_foreground;

const READER_THREAD: &str = "caudra-keys";
/// How often a process whose terminal another job holds looks whether it
/// got it back.
const BACKGROUND_CHECK: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 500_000_000,
};
/// Enough for the bytes of one key, so a paste or an escape sequence reads
/// as more than one byte and does nothing.
const READ_BUFFER: usize = 32;

/// Reads the keys typed at the process's terminal while it lives, and puts
/// the terminal's mode back when dropped.
pub(super) struct Keys {
    original: Termios,
    /// Closing it ends the reader.
    wake: Option<OwnedFd>,
    reader: Option<JoinHandle<()>>,
}

impl Keys {
    /// Starts handing each key typed, a single byte, to `typed`. `None`
    /// unless stdin is the terminal this process holds the foreground of.
    pub(super) fn read(typed: impl FnMut(u8) + Send + 'static) -> Option<Self> {
        let stdin = io::stdin();
        if !stdin.is_terminal() || !in_foreground() {
            return None;
        }
        let original = termios::tcgetattr(&stdin)
            .inspect_err(|error| tracing::warn!(%error, "the terminal mode cannot be read"))
            .ok()?;
        let mut keys = original.clone();
        keys.local_modes
            .remove(LocalModes::ICANON | LocalModes::ECHO);
        keys.special_codes[SpecialCodeIndex::VMIN] = 1;
        keys.special_codes[SpecialCodeIndex::VTIME] = 0;
        termios::tcsetattr(&stdin, OptionalActions::Now, &keys)
            .inspect_err(|error| tracing::warn!(%error, "the terminal cannot read keys"))
            .ok()?;
        let mut held = Self {
            original,
            wake: None,
            reader: None,
        };
        let (woken, wake) = stop_pipe()
            .inspect_err(|error| tracing::warn!(%error, "no pipe to stop reading keys with"))
            .ok()?;
        let reader = thread::Builder::new()
            .name(READER_THREAD.to_owned())
            .spawn(move || read_keys(typed, &woken))
            .inspect_err(|error| tracing::warn!(%error, "no thread to read keys on"))
            .ok()?;
        held.wake = Some(wake);
        held.reader = Some(reader);
        Some(held)
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        drop(self.wake.take());
        if let Some(reader) = self.reader.take()
            && reader.join().is_err()
        {
            tracing::error!("the key reader panicked");
        }
        if !in_foreground() {
            return;
        }
        if let Err(error) = termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.original) {
            tracing::warn!(%error, "the terminal mode was not put back");
        }
    }
}

/// The pipe whose write end closing stops the reader. Neither end reaches a
/// child: a session host outlives a restart, and its copy of the write end
/// would keep the reader, and the restart that waits for it, from ever ending.
fn stop_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let (woken, wake) = io::pipe()?;
    Ok((woken.into(), wake.into()))
}

/// Hands each key typed to `typed` until `woken` closes or the terminal
/// goes.
fn read_keys(mut typed: impl FnMut(u8), woken: &OwnedFd) {
    let stdin = io::stdin();
    let mut buffer = [0; READ_BUFFER];
    loop {
        let mut fds = [
            PollFd::new(&stdin, PollFlags::IN),
            PollFd::new(woken, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => {
                tracing::warn!(%error, "stopped reading keys");
                return;
            }
        }
        let ready = fds[0].revents();
        if !fds[1].revents().is_empty() {
            return;
        }
        if ready.is_empty() {
            continue;
        }
        if !in_foreground() {
            let mut fds = [PollFd::new(woken, PollFlags::IN)];
            match poll(&mut fds, Some(&BACKGROUND_CHECK)) {
                Ok(0) | Err(Errno::INTR) => continue,
                _ => return,
            }
        }
        let read = match rustix::io::read(&stdin, &mut buffer[..]) {
            Ok(0) => return,
            Ok(read) => read,
            Err(Errno::INTR | Errno::AGAIN) => continue,
            Err(error) => {
                tracing::warn!(%error, "stopped reading keys");
                return;
            }
        };
        if let [byte] = buffer[..read] {
            typed(byte);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    const OUTLIVING_CHILD: &str = "sleep";
    const CHILD_SECONDS: &str = "30";
    const HANG_UP_WAIT: Timespec = Timespec {
        tv_sec: 5,
        tv_nsec: 0,
    };

    #[test]
    fn a_child_started_after_the_pipe_does_not_keep_the_reader_waiting() {
        let (woken, wake) = stop_pipe().unwrap();
        let mut child = Command::new(OUTLIVING_CHILD)
            .arg(CHILD_SECONDS)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        drop(wake);
        let mut fds = [PollFd::new(&woken, PollFlags::IN)];
        let ready = poll(&mut fds, Some(&HANG_UP_WAIT));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(ready.unwrap(), 1);
        assert!(fds[0].revents().contains(PollFlags::HUP));
    }
}
