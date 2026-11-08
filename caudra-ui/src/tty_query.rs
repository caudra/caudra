//! Ask the terminal a question and read the answer straight off the tty.
//!
//! crossterm parses neither DECRQSS nor OSC replies, so probes bypass it and
//! read the file descriptor directly. Call these only before the input reader
//! thread spawns, or while it is parked, or it will eat the reply.
//!
//! Every request is terminated with a DA1 request, which every terminal
//! answers even when it ignores the question we actually care about. Without
//! it, a terminal lacking the feature would cost the full timeout on every
//! probe instead of one round trip.

/// The DA1 reply is `ESC [ ? ... c`.
#[cfg(any(unix, test))]
fn da1_answered(buf: &[u8]) -> bool {
    buf.split(|byte| *byte == b'\x1b').skip(1).any(|sequence| {
        let Some(payload) = sequence.strip_prefix(b"[?") else {
            return false;
        };
        let parameters = payload
            .iter()
            .take_while(|byte| byte.is_ascii_digit() || **byte == b';')
            .count();
        parameters > 0 && payload.get(parameters) == Some(&b'c')
    })
}

pub(crate) fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io::{Write, stdin, stdout};
    use std::os::fd::{AsFd, AsRawFd, RawFd};
    use std::time::{Duration, Instant};

    use rustix::{process, termios};

    use super::da1_answered;

    /// Primary device attributes, appended to every request as a terminator.
    const DA1_REQUEST: &[u8] = b"\x1b[c";
    const CHUNK_BYTES: usize = 256;

    pub(crate) fn query(request: &[u8], timeout: Duration) -> Option<Vec<u8>> {
        let (_owned, fd) = open_tty()?;
        let mut out = stdout().lock();
        out.write_all(request).ok()?;
        out.write_all(DA1_REQUEST).ok()?;
        out.flush().ok()?;
        drop(out);

        let deadline = Instant::now() + timeout;
        let mut buf = Vec::with_capacity(CHUNK_BYTES);
        while !da1_answered(&buf) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if !wait_readable(fd, remaining) {
                break;
            }
            let mut chunk = [0u8; CHUNK_BYTES];
            let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n <= 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n as usize]);
        }
        Some(buf)
    }

    fn open_tty() -> Option<(Option<File>, RawFd)> {
        if unsafe { libc::isatty(libc::STDIN_FILENO) } == 1 {
            return in_foreground(stdin()).then_some((None, libc::STDIN_FILENO));
        }
        let file = File::open("/dev/tty").ok()?;
        let fd = file.as_raw_fd();
        in_foreground(&file).then_some((Some(file), fd))
    }

    /// The kernel stops a whole background process group that reads the
    /// terminal (SIGTTIN), and with `tostop` set one that writes to it too.
    fn in_foreground(tty: impl AsFd) -> bool {
        termios::tcgetpgrp(tty).is_ok_and(|group| group == process::getpgrp())
    }

    fn wait_readable(fd: RawFd, timeout: Duration) -> bool {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        unsafe { libc::poll(&mut pfd, 1, ms) > 0 && pfd.revents & libc::POLLIN != 0 }
    }
}

#[cfg(not(unix))]
mod imp {
    use std::time::Duration;

    /// No tty to poke on non-unix; callers fall back to their own defaults.
    pub(crate) fn query(_request: &[u8], _timeout: Duration) -> Option<Vec<u8>> {
        None
    }
}

pub(crate) use imp::query;

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    #[test_case(b"\x1b[?65;1;9c", true; "da1_reply")]
    #[test_case(b"\x1bP1$r0;48:2:1:2:3m\x1b\\", false; "other_reply_only")]
    #[test_case(b"\x1b[?65;1;9", false; "partial_da1")]
    #[test_case(b"\x1b[?997;1nc", false; "appearance_then_typed_c")]
    #[test_case(b"\x1b[?997;2n\x1b[?65;1;9c", true; "appearance_then_da1")]
    #[test_case(b"[?65;1;9c", false; "missing_escape")]
    #[test_case(b"", false; "empty")]
    fn da1(buf: &[u8], expected: bool) {
        assert_eq!(da1_answered(buf), expected);
    }

    #[test_case(b"hello", b"ll", Some(2); "match_in_middle")]
    #[test_case(b"hello", b"h", Some(0); "match_at_start")]
    #[test_case(b"hello", b"xyz", None; "no_match")]
    #[test_case(b"hi", b"hello", None; "needle_longer_than_haystack")]
    fn find_needle(hay: &[u8], needle: &[u8], expected: Option<usize>) {
        assert_eq!(find(hay, needle), expected);
    }

    #[cfg(unix)]
    mod background_group {
        use std::env;
        use std::io::{Read, Write};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::thread;
        use std::time::Duration;

        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

        use super::super::query;

        const ROLE: &str = "CAUDRA_TTY_QUERY_TEST_ROLE";
        const STDIN: &str = "CAUDRA_TTY_QUERY_TEST_STDIN";
        const LEADER: &str = "leader";
        const PROBE: &str = "probe";
        const TERMINAL_STDIN: &str = "terminal";
        const NULL_STDIN: &str = "null";
        const TEST: &str = "tty_query::tests::background_group::a_probe_from_a_background_process_group_returns_without_stopping";
        /// Queued before the probe starts, so one that reads finds input and is stopped.
        const PENDING_REPLY: &[u8] = b"\x1b[?65;1c\n";
        const PROBE_TIMEOUT: Duration = Duration::from_millis(50);
        const PROBE_STOPPED: &str = "the probe was stopped reading its terminal";

        /// Runs as three processes: this test opens a pty, a session leader
        /// holds it as its controlling terminal in the foreground, and the
        /// probe runs in a process group of its own, in the background.
        #[test]
        fn a_probe_from_a_background_process_group_returns_without_stopping() {
            match env::var(ROLE).as_deref() {
                Ok(LEADER) => lead(),
                Ok(PROBE) => assert_eq!(query(b"", PROBE_TIMEOUT), None),
                _ => {
                    for stdin in [TERMINAL_STDIN, NULL_STDIN] {
                        let (succeeded, transcript) = run_leader(stdin);
                        assert!(!transcript.contains(PROBE_STOPPED), "{stdin}: {transcript}");
                        assert!(succeeded, "{stdin}: {transcript}");
                    }
                }
            }
        }

        fn run_leader(stdin: &str) -> (bool, String) {
            let pty = native_pty_system().openpty(PtySize::default()).unwrap();
            let mut reader = pty.master.try_clone_reader().unwrap();
            let mut writer = pty.master.take_writer().unwrap();
            writer.write_all(PENDING_REPLY).unwrap();
            let mut leader = CommandBuilder::new(env::current_exe().unwrap());
            leader.args(["--exact", TEST, "--nocapture"]);
            leader.env(ROLE, LEADER);
            leader.env(STDIN, stdin);
            let mut child = pty.slave.spawn_command(leader).unwrap();
            drop(pty.slave);
            let transcript = thread::spawn(move || {
                let mut transcript = Vec::new();
                let _ = reader.read_to_end(&mut transcript);
                transcript
            });
            let succeeded = child.wait().unwrap().success();
            drop(writer);
            drop(pty.master);
            let transcript = transcript.join().unwrap();
            (succeeded, String::from_utf8_lossy(&transcript).into_owned())
        }

        fn lead() {
            let stdin = match env::var(STDIN).as_deref() {
                Ok(NULL_STDIN) => Stdio::null(),
                _ => Stdio::inherit(),
            };
            let mut probe = Command::new(env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(ROLE, PROBE)
                .stdin(stdin)
                .process_group(0)
                .spawn()
                .unwrap();
            let pid = Pid::from_raw(probe.id() as i32).unwrap();
            let changed = WaitIdOptions::EXITED | WaitIdOptions::STOPPED | WaitIdOptions::NOWAIT;
            let stopped = waitid(WaitId::Pid(pid), changed)
                .unwrap()
                .unwrap()
                .stopped();
            if stopped {
                probe.kill().unwrap();
            }
            let status = probe.wait().unwrap();
            assert!(!stopped, "{PROBE_STOPPED}");
            assert!(status.success());
        }
    }
}
