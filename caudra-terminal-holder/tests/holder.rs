#![cfg(unix)]
// The tests look at the processes they start through libc.
#![allow(unsafe_code)]

use std::env;
use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
#[cfg(target_os = "linux")]
use std::mem;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use caudra_terminal_holder::protocol::{Frame, read_frame};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use caudra_terminal_holder::session;
#[cfg(debug_assertions)]
use caudra_terminal_holder::{EXIT_TTL_ENV, UNANSWERED_ENV};
use caudra_terminal_holder::{
    Error, Event, HOLD_COMMAND, Identity, Info, InputMark, Manager, Scope, Size, Spec, VERSION,
    Writer, ZYGOTE_COMMAND, Zygote, close, close_all, close_these, connect, holders, lock_dir,
    log_path, query, reconnect, socket_path, sockets, spawn,
};
use tempfile::TempDir;
use test_case::test_case;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra-terminal-holder-test");
const DEADLINE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(10);
const SHELL: &str = "/bin/sh";
const PROMPT: &str = "holder-test$ ";
const PATH_VARIABLE: &str = "PATH";
const PROMPT_VARIABLE: &str = "PS1";
const HOME_VARIABLE: &str = "HOME";
const COLS: u16 = 80;
const ROWS: u16 = 24;
const FIRST: &str = "first";
const SECOND: &str = "second";
const SIGHUP_EXIT: i32 = 128 + libc::SIGHUP;
const SIGKILL_EXIT: i32 = 128 + libc::SIGKILL;
const SCOPE_TAG: &str = "test";
const SCRIPT_MODE: u32 = 0o700;
/// Runs what follows `--`, as `systemd-run --scope` does once the scope runs.
const RUNNING_SYSTEMD_RUN: &str =
    "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n";
const BUS_FAILURE: &str = "Failed to connect to bus";
const PASTED: &str = "x";
/// A paste of a megabyte in frames as large as a page sends.
const PASTE_FRAME_BYTES: usize = 64 * 1024;
const PASTE_FRAMES: usize = 16;
/// Twice the output a holder once let a client fall behind by before it
/// dropped it.
#[cfg(target_os = "linux")]
const FLOOD_BYTES: u64 = 16 * 1024 * 1024;
#[cfg(target_os = "linux")]
const WRITTEN_FIELD: &str = "wchar:";
const JOB_MARKER: &str = "job ";
/// Starts a job in a process group of its own that ignores hangups, prints
/// its pid, and then waits for it or exits.
const STARTS_A_STUBBORN_JOB: &str =
    r#"set -m; /bin/sh -c 'trap "" HUP; exec sleep 1000' & echo "job $! started"; "#;
const WAITS: &str = "wait";
const EXITS: &str = "exit 0";
/// What reading a pipe nothing holds open any more gives.
/// What `printf` writes as the alternate screen and bracketed paste set.
const ALTERNATE_AND_PASTE: &str = "\\033[?1049h\\033[?2004h";
const ALTERNATE_AND_PASTE_SET: &[u8] = b"\x1b[?1049h\x1b[?2004h";
/// Past the 2 MiB of output a holder keeps.
const PAST_THE_RING: usize = 3 * 1024 * 1024;
const READY_TO_CLOSE: &str = "ready-to-close";
const SLEEPS: &str = "echo ready-to-close; sleep 1000";
const IGNORES_HANGUPS: &str = "trap '' HUP; echo ready-to-close; sleep 1000";
/// How long a holder in a test keeps an exit no client collected.
#[cfg(debug_assertions)]
const SHORT_EXIT_TTL_MS: &str = "100";
const PIPE_ENDED: usize = 0;

/// A fresh directory of holder sockets, and the environment shells get.
struct Terminals {
    temp: TempDir,
    dir: PathBuf,
}

impl Terminals {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("terminals");
        Self { temp, dir }
    }

    fn spec(&self, id: u64, argv: &[&str]) -> Spec {
        Spec {
            id,
            socket: socket_path(&self.dir, id),
            cwd: self.temp.path().to_owned(),
            command: None,
            token: format!("token-{id}"),
            cols: COLS,
            rows: ROWS,
            argv: argv.iter().map(OsString::from).collect(),
        }
    }

    fn environment(&self) -> Vec<(OsString, OsString)> {
        vec![
            (
                PATH_VARIABLE.into(),
                env::var_os(PATH_VARIABLE).unwrap_or_default(),
            ),
            (PROMPT_VARIABLE.into(), PROMPT.into()),
            (HOME_VARIABLE.into(), self.temp.path().into()),
        ]
    }

    fn launcher(&self, command: &str) -> Command {
        let mut launcher = Command::new(BINARY);
        launcher.arg(command).env_clear().envs(self.environment());
        launcher
    }

    fn spawn(&self, id: u64, argv: &[&str]) -> (Spec, u32) {
        let spec = self.spec(id, argv);
        let pid = spawn(self.launcher(HOLD_COMMAND), &spec).unwrap();
        (spec, pid)
    }
}

impl Drop for Terminals {
    fn drop(&mut self) {
        close_all(&self.dir);
    }
}

/// What the reader thread saw: an event, the end (`Ok(None)`), or an error.
type Received = Result<Option<Event>, Error>;

/// A client whose events a thread reads, checking that output is contiguous.
struct Attached {
    info: Info,
    instance: String,
    sent: u64,
    /// The inputs the holder said it wrote, in order.
    written: Vec<u64>,
    writer: Writer,
    events: Receiver<Received>,
    output: Vec<u8>,
    first_offset: Option<u64>,
    next_offset: Option<u64>,
}

impl Attached {
    fn new(socket: &Path, instance: &str, cursor: u64) -> Self {
        let (mut reader, writer, info) = connect(socket, instance, cursor).unwrap();
        let (sender, events) = channel();
        thread::spawn(move || {
            loop {
                let received = reader.next_event();
                let last = !matches!(received, Ok(Some(_)));
                if sender.send(received).is_err() || last {
                    break;
                }
            }
        });
        Self {
            info,
            instance: instance.to_owned(),
            sent: 0,
            written: Vec::new(),
            writer,
            events,
            output: Vec::new(),
            first_offset: None,
            next_offset: None,
        }
    }

    fn receive(&mut self, deadline: Instant) -> Received {
        let left = deadline.saturating_duration_since(Instant::now());
        self.events.recv_timeout(left).unwrap_or_else(|error| {
            panic!(
                "no event in time ({error}); output so far: {:?}",
                self.text()
            )
        })
    }

    fn record(&mut self, offset: u64, bytes: &[u8]) {
        if let Some(next) = self.next_offset {
            assert_eq!(offset, next, "output is not contiguous");
        }
        self.first_offset.get_or_insert(offset);
        self.next_offset = Some(offset + bytes.len() as u64);
        self.output.extend_from_slice(bytes);
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }

    /// Records output and written inputs, and answers any other event.
    fn next_other(&mut self, deadline: Instant) -> Option<Received> {
        match self.receive(deadline) {
            Ok(Some(Event::Output { offset, bytes })) => self.record(offset, &bytes),
            Ok(Some(Event::Written { source, seq })) => {
                assert_eq!(source, self.instance);
                self.written.push(seq);
            }
            other => return Some(other),
        }
        None
    }

    fn wait_output(&mut self, needle: &str) {
        let deadline = Instant::now() + DEADLINE;
        while !self.text().contains(needle) {
            if let Some(other) = self.next_other(deadline) {
                panic!("expected {needle:?}, got {other:?} after {:?}", self.text());
            }
        }
    }

    /// Reads up to the next event that is no output and no written input.
    fn wait_other(&mut self) -> Received {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(other) = self.next_other(deadline) {
                return other;
            }
        }
    }

    /// Waits until the holder said it wrote `count` inputs.
    fn wait_written(&mut self, count: usize) {
        let deadline = Instant::now() + DEADLINE;
        while self.written.len() < count {
            if let Some(other) = self.next_other(deadline) {
                panic!("expected {count} inputs written, got {other:?}");
            }
        }
    }

    fn wait_exit(&mut self) -> i32 {
        match self.wait_other() {
            Ok(Some(Event::Exited(code))) => code,
            other => panic!("expected the exit, got {other:?}"),
        }
    }

    fn send(&mut self, input: &str) {
        self.sent += 1;
        self.writer
            .input(&self.instance, self.sent, input.as_bytes())
            .unwrap();
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.writer.detach();
    }
}

fn poll_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        thread::sleep(POLL);
    }
}

/// Whether `pid` runs: no zombie, which a holder may leave its shell.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn alive(pid: u32) -> bool {
    session::runs(pid as libc::pid_t)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

fn session_of(pid: u32) -> libc::pid_t {
    // SAFETY: getsid only reads a process's session id.
    unsafe { libc::getsid(pid as libc::pid_t) }
}

fn printed_job(attached: &mut Attached) -> u32 {
    attached.wait_output(" started");
    let text = attached.text();
    let (_, rest) = text.split_once(JOB_MARKER).unwrap();
    rest.split_whitespace().next().unwrap().parse().unwrap()
}

fn group_of(pid: u32) -> libc::pid_t {
    // SAFETY: getpgid only reads a process's group id.
    unsafe { libc::getpgid(pid as libc::pid_t) }
}

fn interactive(terminals: &Terminals, id: u64) -> (Spec, u32, Attached) {
    let (spec, pid) = terminals.spawn(id, &[SHELL]);
    let mut attached = Attached::new(&spec.socket, FIRST, 0);
    attached.wait_output(PROMPT);
    (spec, pid, attached)
}

#[test]
fn holder_outlives_its_launcher_and_its_client() {
    let terminals = Terminals::new();
    let (spec, pid, first) = interactive(&terminals, 1);
    assert_eq!(first.info.pid, pid);
    assert_eq!(first.info.token, spec.token);
    assert_eq!(session_of(pid), pid as libc::pid_t);
    assert_ne!(session_of(pid), session_of(process::id()));
    drop(first);

    let mut second = Attached::new(&spec.socket, SECOND, 0);
    second.send("echo answer-$((6*7))\n");
    second.wait_output("answer-42");
    assert!(alive(pid));
}

#[test]
fn replay_from_a_cursor_is_contiguous() {
    let terminals = Terminals::new();
    let (spec, _) = terminals.spawn(
        1,
        &[
            SHELL,
            "-c",
            "echo first; read line; echo second-$line; read wait",
        ],
    );
    let mut first = Attached::new(&spec.socket, FIRST, 0);
    first.wait_output("first\r\n");
    let cursor = first.next_offset.unwrap();
    first.send("detached\n");
    drop(first);

    let mut second = Attached::new(&spec.socket, SECOND, cursor);
    second.wait_output("second-detached");
    assert_eq!(second.first_offset, Some(cursor));
    drop(second);

    let mut whole = Attached::new(&spec.socket, FIRST, 0);
    assert_eq!(whole.info.start, 0);
    whole.wait_output("second-detached");
    assert_eq!(whole.first_offset, Some(0));
    assert!(whole.text().starts_with("first"));
}

#[test]
fn resize_reaches_the_terminal() {
    let terminals = Terminals::new();
    let (spec, _) = terminals.spawn(1, &[SHELL, "-c", "read go; stty size; read wait"]);
    let mut attached = Attached::new(&spec.socket, FIRST, 0);
    let size = Size {
        cols: 100,
        rows: 40,
        pixel_width: 0,
        pixel_height: 0,
    };
    attached.writer.resize(size.clone()).unwrap();
    attached.send("\n");
    attached.wait_output(&format!("{} {}", size.rows, size.cols));
    drop(attached);

    let again = Attached::new(&spec.socket, SECOND, u64::MAX);
    assert_eq!((again.info.cols, again.info.rows), (size.cols, size.rows));
}

#[test]
fn exit_while_detached_reaches_the_next_client() {
    let terminals = Terminals::new();
    let (spec, pid) = terminals.spawn(1, &[SHELL, "-c", "echo bye; exit 3"]);
    poll_until("the holder reaps the shell", || !alive(pid));

    let mut attached = Attached::new(&spec.socket, FIRST, 0);
    assert_eq!(attached.info.exit, Some(3));
    assert_eq!(attached.wait_exit(), 3);
    assert!(attached.text().contains("bye"));
    drop(attached);
    poll_until("the holder removes its socket", || !spec.socket.exists());
    assert!(!log_path(&terminals.dir, spec.id).exists());
}

/// Each shell says it is ready once it set what a hangup does, so the close
/// never comes first.
#[test_case(SLEEPS, SIGHUP_EXIT ; "hangup")]
#[test_case(IGNORES_HANGUPS, SIGKILL_EXIT ; "kill_after_grace")]
fn close_ends_the_shell_and_the_holder(command: &str, expected: i32) {
    let terminals = Terminals::new();
    let (spec, pid) = terminals.spawn(1, &[SHELL, "-c", command]);
    let mut attached = Attached::new(&spec.socket, FIRST, 0);
    attached.wait_output(READY_TO_CLOSE);
    attached.writer.close().unwrap();
    assert_eq!(attached.wait_exit(), expected);
    poll_until("the holder removes its socket", || !spec.socket.exists());
    assert!(!log_path(&terminals.dir, spec.id).exists());
    poll_until("the shell is gone", || !alive(pid));
}

#[test]
fn another_version_is_refused() {
    let terminals = Terminals::new();
    let (spec, _) = terminals.spawn(1, &[SHELL]);
    let other = VERSION + 1;
    let mut stream = UnixStream::connect(&spec.socket).unwrap();
    let hello = Frame::Hello {
        version: other,
        instance: FIRST.into(),
        cursor: 0,
        resumes: false,
    };
    stream.write_all(&hello.encode()).unwrap();
    match read_frame(&mut stream).unwrap() {
        Some(Frame::Refused { version, reason }) => {
            assert_eq!(version, VERSION);
            assert!(reason.contains(&other.to_string()), "{reason}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    let attached = Attached::new(&spec.socket, SECOND, 0);
    assert_eq!(attached.info.version, VERSION);
}

#[test]
fn second_client_takes_over() {
    let terminals = Terminals::new();
    let (spec, _, mut first) = interactive(&terminals, 1);
    let mut second = Attached::new(&spec.socket, SECOND, u64::MAX);
    match first.wait_other() {
        Ok(Some(Event::Replaced { instance })) => assert_eq!(instance, SECOND),
        other => panic!("expected the replacement, got {other:?}"),
    }
    assert!(!matches!(first.wait_other(), Ok(Some(_))));
    second.send("echo taken-$((40+2))\n");
    second.wait_output("taken-42");
}

#[cfg(debug_assertions)]
#[test]
fn uncollected_exit_ends_the_holder_after_its_ttl() {
    let terminals = Terminals::new();
    let spec = terminals.spec(1, &[SHELL, "-c", "exit 0"]);
    let mut launcher = terminals.launcher(HOLD_COMMAND);
    launcher.env(EXIT_TTL_ENV, SHORT_EXIT_TTL_MS);
    spawn(launcher, &spec).unwrap();
    poll_until("the holder gives up on its exit", || !spec.socket.exists());
    assert!(log_path(&terminals.dir, spec.id).exists());
}

#[test]
fn zygote_forks_holders_that_outlive_it() {
    let terminals = Terminals::new();
    let mut launcher = Command::new(BINARY);
    launcher.arg(ZYGOTE_COMMAND);
    let mut zygote = Zygote::start(launcher).unwrap();
    let specs: Vec<Spec> = (1..=3).map(|id| terminals.spec(id, &[SHELL])).collect();
    for spec in &specs {
        zygote.spawn(spec, terminals.environment()).unwrap();
    }
    // SAFETY: kills the zygote this test started.
    unsafe { libc::kill(zygote.pid() as libc::pid_t, libc::SIGKILL) };
    poll_until("the zygote is gone", || !zygote.alive());
    let ended = zygote.spawn(&terminals.spec(4, &[SHELL]), terminals.environment());
    assert!(matches!(ended, Err(Error::ZygoteEnded)), "{ended:?}");

    for spec in &specs {
        let mut attached = Attached::new(&spec.socket, FIRST, 0);
        assert_eq!(attached.info.token, spec.token);
        attached.wait_output(PROMPT);
        attached.send(&format!("echo terminal-$(({} * 10))\n", spec.id));
        attached.wait_output(&format!("terminal-{}", spec.id * 10));
    }
}

#[test]
fn second_holder_on_a_live_socket_is_refused() {
    let terminals = Terminals::new();
    let (spec, pid) = terminals.spawn(1, &[SHELL]);
    let refused = spawn(terminals.launcher(HOLD_COMMAND), &spec);
    assert!(matches!(refused, Err(Error::NotStarted(_))), "{refused:?}");
    let attached = Attached::new(&spec.socket, FIRST, 0);
    assert_eq!(attached.info.pid, pid);
}

/// A program that switched modes before the output a holder keeps starts
/// gets them back on a page that reads that output: the holder says them.
#[test]
fn the_modes_set_before_the_output_kept_are_said() {
    let terminals = Terminals::new();
    let fill = format!(
        "printf '{ALTERNATE_AND_PASTE}'; head -c {PAST_THE_RING} /dev/zero | tr '\\0' x; exec cat"
    );
    let (spec, _) = terminals.spawn(1, &[SHELL, "-c", &fill]);
    let written = (ALTERNATE_AND_PASTE_SET.len() + PAST_THE_RING) as u64;

    poll_until("the shell wrote past the output kept", || {
        query(&spec.socket).is_ok_and(|info| info.end == written)
    });

    let info = query(&spec.socket).unwrap();
    assert!(info.start > 0, "{info:?}");
    assert_eq!(info.restore, ALTERNATE_AND_PASTE_SET);
}

/// Only the holders a close chose by what they held end, so one started
/// since under a socket chosen before runs on.
#[test]
fn close_these_ends_only_the_holders_chosen() {
    let terminals = Terminals::new();
    let (_, chosen_pid) = terminals.spawn(1, &[SHELL]);
    let chosen: Vec<Identity> = holders(&terminals.dir).iter().map(Info::identity).collect();
    let (later, later_pid) = terminals.spawn(2, &[SHELL]);

    let closed = close_these(&terminals.dir, |info| chosen.contains(&info.identity()));

    assert_eq!(closed, chosen.len());
    poll_until("the chosen shell is gone", || !alive(chosen_pid));
    assert!(alive(later_pid));
    assert_eq!(query(&later.socket).unwrap().pid, later_pid);
}

#[test]
fn one_process_at_a_time_locks_a_holders_directory() {
    let terminals = Terminals::new();

    let first = lock_dir(&terminals.dir).unwrap();
    let second = lock_dir(&terminals.dir).unwrap();
    drop(first);
    let third = lock_dir(&terminals.dir).unwrap();

    assert!(second.is_none());
    assert!(third.is_some());
}

/// A client another replaced cannot attach again as if it still held the
/// terminal, while the one that replaced it can, and either may take the
/// terminal over afresh.
#[test]
fn only_the_client_attached_last_resumes() {
    let terminals = Terminals::new();
    let (spec, pid, mut first) = interactive(&terminals, 1);
    let second = Attached::new(&spec.socket, SECOND, 0);
    assert!(matches!(
        first.wait_other(),
        Ok(Some(Event::Replaced { .. }))
    ));

    let stale = reconnect(&spec.socket, FIRST, 0).map(|(_, _, info)| info.pid);
    let resumed = reconnect(&spec.socket, SECOND, 0).map(|(_, _, info)| info.pid);
    let taken_over = connect(&spec.socket, FIRST, 0).map(|(_, _, info)| info.pid);

    assert!(
        matches!(&stale, Err(Error::Replaced(by)) if by == SECOND),
        "{stale:?}"
    );
    assert_eq!(resumed.unwrap(), pid);
    assert_eq!(taken_over.unwrap(), pid);
    drop(second);
}

#[test]
fn close_all_ends_every_holder_and_clears_dead_sockets() {
    let terminals = Terminals::new();
    let pids: Vec<u32> = (1..=2).map(|id| terminals.spawn(id, &[SHELL]).1).collect();
    drop(UnixListener::bind(socket_path(&terminals.dir, 9)).unwrap());
    assert_eq!(holders(&terminals.dir).len(), pids.len());

    assert_eq!(close_all(&terminals.dir), pids.len());
    poll_until("every socket is gone", || {
        sockets(&terminals.dir).is_empty()
    });
    for pid in pids {
        poll_until("the shell is gone", || !alive(pid));
    }
}

/// A stand-in for `systemd-run`, which runs `script`.
fn systemd_run(terminals: &Terminals, script: &str) -> Scope {
    let path = terminals.temp.path().join("systemd-run");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(SCRIPT_MODE)).unwrap();
    Scope::new(Manager::User, path)
}

#[test]
fn zygote_and_holder_start_through_a_scope() {
    let terminals = Terminals::new();
    let scope = systemd_run(&terminals, RUNNING_SYSTEMD_RUN);
    let mut launcher = scope.command(Path::new(BINARY), SCOPE_TAG);
    launcher.arg(ZYGOTE_COMMAND);
    let mut zygote = Zygote::start(launcher).unwrap();
    let through_zygote = terminals.spec(1, &[SHELL]);
    zygote
        .spawn(&through_zygote, terminals.environment())
        .unwrap();
    let mut launcher = scope.command(Path::new(BINARY), SCOPE_TAG);
    launcher.arg(HOLD_COMMAND).envs(terminals.environment());
    let alone = terminals.spec(2, &[SHELL]);
    spawn(launcher, &alone).unwrap();

    for spec in [through_zygote, alone] {
        Attached::new(&spec.socket, FIRST, 0).wait_output(PROMPT);
    }
}

#[test_case(ZYGOTE_COMMAND ; "zygote")]
#[test_case(HOLD_COMMAND ; "holder")]
fn a_launcher_that_ends_without_an_answer_says_why(command: &str) {
    let terminals = Terminals::new();
    let failing = format!("#!/bin/sh\necho '{BUS_FAILURE}' >&2\nexit 1\n");
    let mut launcher = systemd_run(&terminals, &failing).command(Path::new(BINARY), SCOPE_TAG);
    launcher.arg(command);
    let started = match command {
        ZYGOTE_COMMAND => Zygote::start(launcher).map(|zygote| zygote.pid()),
        _ => spawn(launcher, &terminals.spec(1, &[SHELL])),
    };
    assert!(
        matches!(&started, Err(Error::NoAnswer(said)) if said == BUS_FAILURE),
        "{started:?}"
    );
}

#[test_case(false ; "on_the_attached_connection")]
#[test_case(true ; "on_a_connection_of_its_own")]
fn close_behind_a_paste_the_program_never_reads_ends_the_holder(own_connection: bool) {
    let terminals = Terminals::new();
    let (spec, pid) = terminals.spawn(1, &[SHELL, "-c", "echo ready; sleep 1000"]);
    let mut attached = Attached::new(&spec.socket, FIRST, 0);
    attached.wait_output("ready");
    let paste = PASTED.repeat(PASTE_FRAME_BYTES);
    for _ in 0..PASTE_FRAMES {
        attached.send(&paste);
    }

    if own_connection {
        close(&spec.socket).unwrap();
    } else {
        attached.writer.close().unwrap();
    }

    attached.wait_exit();
    poll_until("the holder removes its socket", || !spec.socket.exists());
    poll_until("the shell is gone", || !alive(pid));
}

#[test]
fn input_sent_again_is_answered_but_written_once() {
    let terminals = Terminals::new();
    let (spec, _) = terminals.spawn(
        1,
        &[SHELL, "-c", "while read line; do echo got-$line; done"],
    );
    let mut attached = Attached::new(&spec.socket, FIRST, 0);
    attached.send("one\n");
    attached.writer.input(FIRST, 1, b"one\n").unwrap();
    attached.send("two\n");

    attached.wait_written(3);
    attached.wait_output("got-two");
    assert_eq!(attached.written, [1, 1, 2]);
    assert_eq!(attached.text().matches("got-one").count(), 1);
    drop(attached);
    let again = Attached::new(&spec.socket, SECOND, u64::MAX);
    assert_eq!(
        again.info.inputs,
        [InputMark {
            source: FIRST.into(),
            accepted: 2,
            written: 2,
        }]
    );
}

/// What `/proc/<pid>/io` says the process wrote so far.
#[cfg(target_os = "linux")]
fn bytes_written(pid: u32) -> u64 {
    fs::read_to_string(format!("/proc/{pid}/io"))
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix(WRITTEN_FIELD)?.trim().parse().ok())
        .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn a_flood_waits_for_a_client_that_reads_nothing_instead_of_dropping_it() {
    let terminals = Terminals::new();
    let (spec, pid) = terminals.spawn(1, &[SHELL, "-c", "exec yes"]);
    let (mut reader, _writer, _) = connect(&spec.socket, FIRST, 0).unwrap();
    let mut seen = bytes_written(pid);
    poll_until("the flood waits in the terminal", || {
        let now = bytes_written(pid);
        mem::replace(&mut seen, now) == now
    });

    let mut next = 0;
    while next < FLOOD_BYTES {
        match reader.next_event().unwrap() {
            Some(Event::Output { offset, bytes }) => {
                assert_eq!(offset, next, "output is not contiguous");
                next += bytes.len() as u64;
            }
            other => panic!("expected output, got {other:?}"),
        }
    }
}

#[test_case(WAITS ; "while_the_shell_runs")]
#[test_case(EXITS ; "after_the_shell_exited")]
fn close_ends_a_job_that_ignores_hangups_in_a_group_of_its_own(then: &str) {
    let terminals = Terminals::new();
    let script = format!("{STARTS_A_STUBBORN_JOB}{then}");
    let (spec, shell) = terminals.spawn(1, &[SHELL, "-c", &script]);
    let mut attached = Attached::new(&spec.socket, FIRST, 0);
    let job = printed_job(&mut attached);
    assert!(alive(job));
    assert_eq!(session_of(job), shell as libc::pid_t);
    assert_ne!(group_of(job), shell as libc::pid_t);

    close(&spec.socket).unwrap();

    attached.wait_exit();
    poll_until("the job is gone", || !alive(job));
}

#[cfg(debug_assertions)]
#[test]
fn a_zygote_child_that_ends_without_an_answer_is_an_error() {
    let terminals = Terminals::new();
    let mut zygote = Zygote::start(terminals.launcher(ZYGOTE_COMMAND)).unwrap();
    let mut vanishing = terminals.environment();
    vanishing.push((UNANSWERED_ENV.into(), OsString::new()));

    let unanswered = zygote.spawn(&terminals.spec(1, &[SHELL]), vanishing);

    assert!(
        matches!(unanswered, Err(Error::NotStarted(_))),
        "{unanswered:?}"
    );
    let spec = terminals.spec(2, &[SHELL]);
    zygote.spawn(&spec, terminals.environment()).unwrap();
    Attached::new(&spec.socket, FIRST, 0).wait_output(PROMPT);
}

/// A pipe whose write end the processes this test starts inherit.
fn inherited_pipe() -> (PipeReader, PipeWriter) {
    let (reader, writer) = io::pipe().unwrap();
    // SAFETY: clears close-on-exec on the descriptor this test owns.
    unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFD, 0) };
    (reader, writer)
}

fn ends_in_time(reader: PipeReader) -> bool {
    let (ended, end) = channel();
    thread::spawn(move || {
        let mut reader = reader;
        let read = reader.read(&mut [0; 1]).unwrap_or(PIPE_ENDED);
        ended.send(read).ok();
    });
    end.recv_timeout(DEADLINE) == Ok(PIPE_ENDED)
}

#[test_case(ZYGOTE_COMMAND ; "zygote")]
#[test_case(HOLD_COMMAND ; "holder")]
fn holders_and_shells_keep_no_descriptor_their_launcher_inherited(command: &str) {
    let terminals = Terminals::new();
    let (reader, writer) = inherited_pipe();
    let spec = terminals.spec(1, &[SHELL]);
    let zygote = match command {
        ZYGOTE_COMMAND => {
            let mut zygote = Zygote::start(terminals.launcher(ZYGOTE_COMMAND)).unwrap();
            zygote.spawn(&spec, terminals.environment()).unwrap();
            Some(zygote)
        }
        _ => {
            spawn(terminals.launcher(HOLD_COMMAND), &spec).unwrap();
            None
        }
    };
    Attached::new(&spec.socket, FIRST, 0).wait_output(PROMPT);
    drop(writer);

    assert!(ends_in_time(reader));
    drop(zygote);
}
