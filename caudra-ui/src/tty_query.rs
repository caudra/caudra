//! Ask the terminal a question without consuming the user's input.
//!
//! Probes use crossterm's shared parser, which queues keys and pastes for the
//! input reader. Call before that reader spawns, or while it is parked.
//!
//! Every request is terminated with a DA1 request, which every terminal
//! answers even when it ignores the question we actually care about. Without
//! it, a terminal lacking the feature would cost the full timeout on every
//! probe instead of one round trip.

/// The DA1 reply is `ESC [ ? ... c`.
#[cfg(test)]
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
    use std::io::stdin;
    use std::os::fd::AsFd;
    use std::time::Duration;

    use rustix::{process, termios};

    pub(crate) fn query(request: &[u8], timeout: Duration) -> Option<Vec<u8>> {
        if !foreground_tty() {
            return None;
        }
        crossterm::event::query_terminal(request, timeout).ok()
    }

    fn foreground_tty() -> bool {
        if termios::isatty(stdin()) {
            return in_foreground(stdin());
        }
        File::open("/dev/tty").is_ok_and(in_foreground)
    }

    /// The kernel stops a whole background process group that reads the
    /// terminal (SIGTTIN), and with `tostop` set one that writes to it too.
    fn in_foreground(tty: impl AsFd) -> bool {
        termios::tcgetpgrp(tty).is_ok_and(|group| group == process::getpgrp())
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
    mod startup_input {
        use std::env;
        use std::io::{BufRead, BufReader, Read, Write, stdin, stdout};
        use std::time::Duration;

        use crossterm::{event, terminal};
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        use rustix::event::{PollFd, PollFlags};
        use rustix::io::retry_on_intr;
        use rustix::process::{Signal, getpid, kill_process};

        use crate::app::{Msg, tests::test_app};

        use super::super::query;

        const CHILD: &str = "CAUDRA_STARTUP_INPUT_TEST";
        const TEST: &str =
            "tty_query::tests::startup_input::probe_input_reaches_the_composer_in_order";
        const READY: &str = "probe ready";
        const REQUEST: &[u8] = b"\x1b]11;?\x07";
        const INPUT: &[u8] = "a\x1b]11;rgb:0000/0000/0000\x07界\x1b[?65;1c\x1b[DZ".as_bytes();
        const EXPECTED: &str = "aZ界";
        const LOST: &str = "keys read during startup probes must reach the composer in order";
        const RESIZE_TEST: &str =
            "tty_query::tests::startup_input::a_key_typed_as_the_terminal_resizes_is_read";
        const READ_TIMEOUT: Duration = Duration::from_secs(10);
        const TYPED: char = 'k';
        const KEY_LOST: &str = "a key typed as the terminal resizes must be read";
        const RESIZE_LOST: &str = "a resize as a key is typed must be read";
        const TIMEOUT: Duration = Duration::from_secs(1);

        #[test]
        fn probe_input_reaches_the_composer_in_order() {
            if env::var_os(CHILD).is_some() {
                terminal::enable_raw_mode().unwrap();
                println!("{READY}");
                stdout().flush().unwrap();
                query(REQUEST, TIMEOUT).unwrap();
                let mut app = test_app();
                while event::poll(Duration::ZERO).unwrap() {
                    if let event::Event::Key(key) = event::read().unwrap() {
                        app.update(Msg::Key(key));
                    }
                }
                assert_eq!(app.input_box.buffer.value(), EXPECTED, "{LOST}");
                return;
            }
            type_into_child(TEST, INPUT);
        }

        #[test]
        fn a_key_typed_as_the_terminal_resizes_is_read() {
            if env::var_os(CHILD).is_some() {
                terminal::enable_raw_mode().unwrap();
                assert!(!event::poll(Duration::ZERO).unwrap());
                kill_process(getpid(), Signal::WINCH).unwrap();
                println!("{READY}");
                stdout().flush().unwrap();
                retry_on_intr(|| {
                    rustix::event::poll(&mut [PollFd::new(&stdin(), PollFlags::IN)], None)
                })
                .unwrap();
                let mut events = Vec::new();
                while events.len() < 2 && event::poll(READ_TIMEOUT).unwrap() {
                    events.push(event::read().unwrap());
                }
                assert!(
                    events.contains(&event::Event::Key(event::KeyCode::Char(TYPED).into())),
                    "{KEY_LOST}: {events:?}"
                );
                assert!(
                    events
                        .iter()
                        .any(|event| matches!(event, event::Event::Resize(..))),
                    "{RESIZE_LOST}: {events:?}"
                );
                return;
            }
            type_into_child(RESIZE_TEST, TYPED.to_string().as_bytes());
        }

        /// Runs `test` as a child on a terminal of its own and types `input` once it is ready.
        fn type_into_child(test: &str, input: &[u8]) {
            let pty = native_pty_system().openpty(PtySize::default()).unwrap();
            let mut reader = BufReader::new(pty.master.try_clone_reader().unwrap());
            let mut writer = pty.master.take_writer().unwrap();
            let mut command = CommandBuilder::new(env::current_exe().unwrap());
            command.args(["--exact", test, "--nocapture"]);
            command.env(CHILD, "1");
            let mut child = pty.slave.spawn_command(command).unwrap();
            drop(pty.slave);
            let mut transcript = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0, "{transcript}");
                transcript.push_str(&line);
                if line.contains(READY) {
                    break;
                }
            }
            writer.write_all(input).unwrap();
            let _ = reader.read_to_string(&mut transcript);
            assert!(child.wait().unwrap().success(), "{transcript}");
        }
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
