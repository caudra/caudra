//! The processes of a terminal's session: every process whose session its
//! shell leads, whichever process group it is in. A process that starts a
//! session of its own leaves the terminal's.

#[cfg(target_os = "linux")]
use std::fs;
use std::io;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use std::process::Command;
#[cfg(any(test, not(any(target_os = "linux", target_os = "macos"))))]
use std::process::Output;
#[cfg(any(target_os = "linux", test))]
use std::str;

use libc::{c_int, pid_t};

use crate::sys;

#[cfg(target_os = "linux")]
const PROC: &str = "/proc";
#[cfg(target_os = "linux")]
const STAT: &str = "stat";
#[cfg(target_os = "linux")]
const TASKS: &str = "task";
#[cfg(any(test, not(any(target_os = "linux", target_os = "macos"))))]
const PS: &str = "ps";

/// The processes on this machine as closing a terminal sees them, so a test
/// can stand in a table of its own.
pub trait ProcessTable {
    /// The processes in `session` that have not exited, or why they could
    /// not be listed.
    fn members(&self, session: pid_t) -> io::Result<Vec<pid_t>>;
    /// The session `pid` is in now, or `None` once it is gone.
    fn session_of(&self, pid: pid_t) -> Option<pid_t>;
    fn send(&self, pid: pid_t, signal: c_int);
}

/// What [`signal_session`] found.
#[derive(Debug)]
pub struct Signalled {
    pub found: usize,
    /// Why the table could not be listed, when it could not.
    pub unlisted: Option<io::Error>,
}

/// Sends `signal` to every member of `session`, each only once it is still
/// in the session, as one that exited since the table was read may have left
/// its process id to another process. A table that could not be listed
/// counts as one process still running, as nothing says the session is
/// empty, and only the session's leader gets the signal.
pub fn signal_session(
    table: &impl ProcessTable,
    session: pid_t,
    signal: Option<c_int>,
) -> Signalled {
    if session <= 0 {
        return Signalled {
            found: 0,
            unlisted: None,
        };
    }
    let signal_each = |members: Vec<pid_t>| {
        members
            .into_iter()
            .filter(|pid| table.session_of(*pid) == Some(session))
            .inspect(|pid| {
                if let Some(signal) = signal {
                    table.send(*pid, signal);
                }
            })
            .count()
    };
    match table.members(session) {
        Ok(members) => Signalled {
            found: signal_each(members),
            unlisted: None,
        },
        Err(error) => Signalled {
            found: signal_each(vec![session]).max(1),
            unlisted: Some(error),
        },
    }
}

pub struct SystemTable;

impl ProcessTable for SystemTable {
    /// Every process whose `/proc` stat names `session` and that still runs
    /// a thread, and every process whose stat could not be read but whose
    /// session is `session`, so none goes unsignalled.
    #[cfg(target_os = "linux")]
    fn members(&self, session: pid_t) -> io::Result<Vec<pid_t>> {
        Ok(fs::read_dir(PROC)?
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let pid = entry.file_name().to_str()?.parse::<pid_t>().ok()?;
                let stat = fs::read(entry.path().join(STAT)).ok();
                let stat = stat.as_deref().and_then(parse_stat);
                in_session(
                    stat,
                    session,
                    || self.session_of(pid),
                    || threads_run(&entry.path()),
                )
                .then_some(pid)
            })
            .collect())
    }

    /// Every process libproc lists whose session is `session` and that is no
    /// zombie.
    #[cfg(target_os = "macos")]
    fn members(&self, session: pid_t) -> io::Result<Vec<pid_t>> {
        let mut pids = sys::all_pids()?;
        pids.retain(|pid| self.session_of(*pid) == Some(session) && !sys::zombie(*pid));
        Ok(pids)
    }

    /// Every process `ps` lists whose session is `session` and that is no
    /// zombie: other Unix systems share no call that lists processes.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn members(&self, session: pid_t) -> io::Result<Vec<pid_t>> {
        const PS_ARGS: [&str; 7] = ["-A", "-o", "pid=", "-o", "sid=", "-o", "stat="];
        ps_members(&Command::new(PS).args(PS_ARGS).output()?, session)
    }

    fn session_of(&self, pid: pid_t) -> Option<pid_t> {
        sys::session_of(pid)
    }

    fn send(&self, pid: pid_t, signal: c_int) {
        sys::signal_process(pid, signal);
    }
}

/// Whether `pid` is a process that has not exited.
#[cfg(target_os = "linux")]
pub fn runs(pid: pid_t) -> bool {
    fs::read(Path::new(PROC).join(pid.to_string()).join(STAT))
        .ok()
        .as_deref()
        .and_then(parse_stat)
        .is_some_and(|stat| !stat.zombie)
}

/// Whether `pid` is a process that has not exited.
#[cfg(target_os = "macos")]
pub fn runs(pid: pid_t) -> bool {
    !sys::zombie(pid)
}

/// What closing a terminal reads of a `/proc/<pid>/stat`.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq)]
struct Stat {
    session: pid_t,
    zombie: bool,
    /// `None` where the stat ends before it.
    threads: Option<u32>,
}

/// The fields after the command name, which is in parentheses and may hold
/// any bytes, `)` and newlines among them, so they start after the last `)`.
#[cfg(any(target_os = "linux", test))]
fn parse_stat(stat: &[u8]) -> Option<Stat> {
    const ZOMBIE: &str = "Z";
    /// Between the state and the session: the parent and the process group.
    const FIELDS_BEFORE_SESSION: usize = 2;
    /// Between the session and the thread count: the terminal and its
    /// group, the flags, four fault counts, four times, the priority and
    /// the nice value.
    const FIELDS_BEFORE_THREADS: usize = 13;
    let name_end = stat.iter().rposition(|byte| *byte == b')')?;
    let mut fields = str::from_utf8(&stat[name_end + 1..])
        .ok()?
        .split_ascii_whitespace();
    let state = fields.next()?;
    let session = fields.nth(FIELDS_BEFORE_SESSION)?.parse().ok()?;
    Some(Stat {
        session,
        zombie: state == ZOMBIE,
        threads: fields
            .nth(FIELDS_BEFORE_THREADS)
            .and_then(|threads| threads.parse().ok()),
    })
}

/// Whether a process whose stat reads `stat` runs in `session`. One whose
/// stat could not be read or parsed counts by `session_of`, so no process
/// goes unsignalled for a stat that is not as expected. A zombie counts while
/// its stat counts more threads than one, or names none, or `threads_run`, as
/// a first thread that exited leaves its process a zombie whose other threads
/// still run.
#[cfg(any(target_os = "linux", test))]
fn in_session(
    stat: Option<Stat>,
    session: pid_t,
    session_of: impl FnOnce() -> Option<pid_t>,
    threads_run: impl FnOnce() -> bool,
) -> bool {
    match stat {
        Some(stat) => {
            stat.session == session
                && (!stat.zombie || stat.threads.is_none_or(|threads| threads > 1) || threads_run())
        }
        None => session_of() == Some(session),
    }
}

/// Whether a thread of the process at `/proc/<pid>` is no zombie. A thread
/// list or a thread's stat that cannot be read, or a stat not as expected,
/// counts as running: Linux may hide the list once the first thread ended.
#[cfg(target_os = "linux")]
fn threads_run(process: &Path) -> bool {
    let Ok(threads) = fs::read_dir(process.join(TASKS)) else {
        return true;
    };
    threads.into_iter().any(|thread| {
        thread
            .and_then(|thread| fs::read(thread.path().join(STAT)))
            .map_or(true, |stat| {
                parse_stat(&stat).is_none_or(|stat| !stat.zombie)
            })
    })
}

/// The members of `session` in what `ps` listed, or why it failed: a `ps`
/// that exited with an error may have listed only some processes.
#[cfg(any(test, not(any(target_os = "linux", target_os = "macos"))))]
fn ps_members(listed: &Output, session: pid_t) -> io::Result<Vec<pid_t>> {
    const ZOMBIE: char = 'Z';
    if !listed.status.success() {
        return Err(io::Error::other(format!(
            "{PS} exited with {}: {}",
            listed.status,
            String::from_utf8_lossy(&listed.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<pid_t>().ok()?;
            let in_session = fields.next()?.parse::<pid_t>().ok()? == session;
            let zombie = fields.next()?.starts_with(ZOMBIE);
            (in_session && !zombie).then_some(pid)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};
    use std::sync::Mutex;
    #[cfg(target_os = "linux")]
    use std::{
        fs, path::PathBuf, process, process::Command, thread, time::Duration, time::Instant,
    };

    use libc::{c_int, pid_t};
    #[cfg(target_os = "linux")]
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{ProcessTable, Stat, in_session, parse_stat, ps_members, signal_session};
    #[cfg(target_os = "linux")]
    use super::{STAT, TASKS, threads_run};

    const UNLISTED: &str = "the process table could not be listed";
    const SESSION: pid_t = 100;
    const OTHER_SESSION: pid_t = 999;
    const SHELL_PID: pid_t = 100;
    const BACKGROUND_PID: pid_t = 205;
    const REUSED_PID: pid_t = 300;
    /// Where a wait status holds the exit code.
    const WAIT_STATUS_SHIFT: i32 = 8;
    #[cfg(target_os = "linux")]
    const THREAD: &str = "1";
    #[cfg(target_os = "linux")]
    const OTHER_THREAD: &str = "2";
    #[cfg(target_os = "linux")]
    const ZOMBIE_STAT: &str = "1 (sh) Z 1 1 1";
    #[cfg(target_os = "linux")]
    const RUNNING_STAT: &str = "2 (sh) S 1 1 1";
    #[cfg(target_os = "linux")]
    const EXITS_AT_ONCE: &str = "/bin/true";
    #[cfg(target_os = "linux")]
    const WAIT: Duration = Duration::from_secs(10);
    #[cfg(target_os = "linux")]
    const POLL: Duration = Duration::from_millis(10);

    /// A process table of fixed members, whose sessions may have changed
    /// since it was read.
    struct FakeTable {
        /// `None` for a table that could not be listed.
        members: Option<Vec<pid_t>>,
        sessions: HashMap<pid_t, pid_t>,
        sent: Mutex<Vec<(pid_t, c_int)>>,
    }

    impl FakeTable {
        fn sent(&self) -> Vec<(pid_t, c_int)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl ProcessTable for FakeTable {
        fn members(&self, _session: pid_t) -> io::Result<Vec<pid_t>> {
            self.members
                .clone()
                .ok_or_else(|| io::Error::other(UNLISTED))
        }

        fn session_of(&self, pid: pid_t) -> Option<pid_t> {
            self.sessions.get(&pid).copied()
        }

        fn send(&self, pid: pid_t, signal: c_int) {
            self.sent.lock().unwrap().push((pid, signal));
        }
    }

    #[test_case(Some(libc::SIGHUP) ; "hangup")]
    #[test_case(Some(libc::SIGKILL) ; "kill")]
    #[test_case(None ; "count")]
    fn session_signal_reaches_every_group_and_skips_a_reused_pid(signal: Option<c_int>) {
        let table = FakeTable {
            members: Some(vec![SHELL_PID, BACKGROUND_PID, REUSED_PID]),
            sessions: HashMap::from([
                (SHELL_PID, SESSION),
                (BACKGROUND_PID, SESSION),
                (REUSED_PID, OTHER_SESSION),
            ]),
            sent: Mutex::default(),
        };

        let signalled = signal_session(&table, SESSION, signal);

        let expected: Vec<(pid_t, c_int)> = signal
            .map(|signal| vec![(SHELL_PID, signal), (BACKGROUND_PID, signal)])
            .unwrap_or_default();
        assert_eq!(signalled.found, 2);
        assert!(signalled.unlisted.is_none());
        assert_eq!(table.sent(), expected);
    }

    #[test]
    fn no_session_signals_nothing() {
        let table = FakeTable {
            members: Some(vec![SHELL_PID]),
            sessions: HashMap::from([(SHELL_PID, 0)]),
            sent: Mutex::default(),
        };

        let signalled = signal_session(&table, 0, Some(libc::SIGKILL));

        assert_eq!(signalled.found, 0);
        assert!(table.sent().is_empty());
    }

    #[test_case(true ; "shell_runs")]
    #[test_case(false ; "shell_gone")]
    fn table_that_could_not_be_listed_signals_the_shell_and_counts_one_running(shell_runs: bool) {
        let table = FakeTable {
            members: None,
            sessions: HashMap::from_iter(shell_runs.then_some((SHELL_PID, SESSION))),
            sent: Mutex::default(),
        };

        let signalled = signal_session(&table, SESSION, Some(libc::SIGKILL));

        let expected: Vec<(pid_t, c_int)> = shell_runs
            .then_some((SHELL_PID, libc::SIGKILL))
            .into_iter()
            .collect();
        assert_eq!(signalled.found, 1);
        assert_eq!(signalled.unlisted.unwrap().to_string(), UNLISTED);
        assert_eq!(table.sent(), expected);
    }

    #[test_case(b"42 (\xff\xfe) S 1 42 42 0 -1", Some(Stat { session: 42, zombie: false, threads: None }) ; "name_not_utf8")]
    #[test_case(b"42 (a) b (c) Z 1 42 77 0", Some(Stat { session: 77, zombie: true, threads: None }) ; "name_with_parentheses")]
    #[test_case(b"42 (two\nlines and spaces) S 1 2 3 4", Some(Stat { session: 3, zombie: false, threads: None }) ; "name_with_a_newline_and_spaces")]
    #[test_case(b"42 (sh) Z 1 42 77 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 3 0 100", Some(Stat { session: 77, zombie: true, threads: Some(3) }) ; "zombie_counting_its_threads")]
    #[test_case(b"42 (cut short) S 1", None ; "too_few_fields")]
    #[test_case(b"42 no name S 1 2 3", None ; "no_name")]
    fn stat_fields_follow_the_last_parenthesis(stat: &[u8], expected: Option<Stat>) {
        assert_eq!(parse_stat(stat), expected);
    }

    #[test_case(Some(Stat { session: SESSION, zombie: false, threads: Some(1) }), None, false, true ; "member")]
    #[test_case(Some(Stat { session: SESSION, zombie: true, threads: Some(1) }), None, false, false ; "zombie")]
    #[test_case(Some(Stat { session: SESSION, zombie: true, threads: Some(1) }), None, true, true ; "zombie_whose_other_thread_runs")]
    #[test_case(Some(Stat { session: SESSION, zombie: true, threads: Some(2) }), None, false, true ; "zombie_counting_another_thread")]
    #[test_case(Some(Stat { session: SESSION, zombie: true, threads: None }), None, false, true ; "zombie_counting_no_threads")]
    #[test_case(Some(Stat { session: OTHER_SESSION, zombie: true, threads: Some(2) }), None, true, false ; "other_session")]
    #[test_case(None, Some(SESSION), false, true ; "unparsed_but_in_the_session")]
    #[test_case(None, None, true, false ; "unparsed_and_gone")]
    fn process_counts_by_its_stat_or_else_by_its_session(
        stat: Option<Stat>,
        session_of: Option<pid_t>,
        threads_run: bool,
        member: bool,
    ) {
        assert_eq!(
            in_session(stat, SESSION, || session_of, || threads_run),
            member
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn process_runs_while_a_thread_of_it_is_no_zombie() {
        let mut exits = Command::new(EXITS_AT_ONCE).spawn().unwrap();
        let exited = PathBuf::from(format!("/proc/{}", exits.id()));
        let deadline = Instant::now() + WAIT;
        while !fs::read(exited.join(STAT))
            .ok()
            .as_deref()
            .and_then(parse_stat)
            .is_some_and(|stat| stat.zombie)
        {
            assert!(Instant::now() < deadline, "the child did not exit in time");
            thread::sleep(POLL);
        }

        let zombie_runs = threads_run(&exited);
        let this_runs = threads_run(&PathBuf::from(format!("/proc/{}", process::id())));
        exits.wait().unwrap();

        assert!(!zombie_runs);
        assert!(this_runs);
    }

    #[cfg(target_os = "linux")]
    #[test_case(None, true ; "no_thread_list")]
    #[test_case(Some(&[(THREAD, None)]), true ; "unreadable_thread_stat")]
    #[test_case(Some(&[(THREAD, Some(ZOMBIE_STAT))]), false ; "zombie_thread")]
    #[test_case(Some(&[(THREAD, Some(ZOMBIE_STAT)), (OTHER_THREAD, Some(RUNNING_STAT))]), true ; "running_thread")]
    fn process_runs_unless_every_thread_reads_as_a_zombie(
        threads: Option<&[(&str, Option<&str>)]>,
        runs: bool,
    ) {
        let process = TempDir::new().unwrap();
        for (thread, stat) in threads.into_iter().flatten() {
            let thread = process.path().join(TASKS).join(thread);
            fs::create_dir_all(&thread).unwrap();
            match stat {
                Some(stat) => fs::write(thread.join(STAT), stat).unwrap(),
                None => fs::create_dir(thread.join(STAT)).unwrap(),
            }
        }

        assert_eq!(threads_run(process.path()), runs);
    }

    #[test_case(0, Ok(vec![SHELL_PID]) ; "listed")]
    #[test_case(1, Err(()) ; "ps_failed")]
    fn ps_counts_only_once_it_listed_every_process(code: i32, members: Result<Vec<pid_t>, ()>) {
        let listed = Output {
            status: ExitStatus::from_raw(code << WAIT_STATUS_SHIFT),
            stdout: format!("{SHELL_PID} {SESSION} S\n{REUSED_PID} {OTHER_SESSION} S\n{BACKGROUND_PID} {SESSION} Z\n")
                .into_bytes(),
            stderr: Vec::new(),
        };

        assert_eq!(ps_members(&listed, SESSION).map_err(|_| ()), members);
    }
}
