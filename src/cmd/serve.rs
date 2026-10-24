use std::any::Any;
use std::net::{IpAddr, SocketAddr};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_acp::AcpHost;
use caudra_serve::{
    AcpConnector, AcpInput, AcpOutput, AcpStopError, Claim, HostSessions, Instance, READY_LINE,
    RUNNING_LINE, Running, STOPPED_LINE, ServeError, VERSION, pid_line, print_line,
    sessions_may_run,
};
use caudra_storage::sessions::OpenSession;
use caudra_storage::{EphemeralRoot, StateDir, hold_instance};
use color_eyre::Result;
use color_eyre::eyre::Context;

use super::HeldToExit;
use super::acp::{self, Served, ServedGuards};
use crate::cli::Cli;
use crate::setup;

/// Long enough for a server that is still starting to publish its address,
/// or one that is stopping to let go.
const CLAIM_BUDGET: Duration = Duration::from_secs(5);
const STOP_BUDGET: Duration = Duration::from_secs(5);
const VERSION_MISMATCH: u8 = 2;
const OTHER_VERSION: &str = "Pass --replace to serve this one instead.";

/// The server's one ACP host, which every browser socket connects to until
/// the stop takes it.
struct SharedHost(Mutex<Option<AcpHost>>);

impl SharedHost {
    fn host(&self) -> MutexGuard<'_, Option<AcpHost>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl HostSessions for SharedHost {
    /// Asks the host without holding it, so a stop never waits on the answer.
    fn open_sessions(&self) -> Vec<OpenSession> {
        let asked = self.host().as_ref().map(AcpHost::sessions);
        asked.map(smol::block_on).unwrap_or_default()
    }
}

impl AcpConnector for SharedHost {
    fn connect(&self, input: AcpInput, output: AcpOutput) {
        if let Some(host) = self.host().as_ref() {
            host.connect(input, output);
        }
    }

    /// Stops every session, answering its prompts and releasing its lease.
    fn shutdown(&self) -> Result<(), AcpStopError> {
        let Some(host) = self.host().take() else {
            return Ok(());
        };
        Ok(smol::block_on(host.shutdown())?)
    }
}

pub fn run(
    port: u16,
    bind: IpAddr,
    replace: bool,
    cli: &Cli,
    held: &mut HeldToExit,
) -> Result<ExitCode> {
    let started = Instant::now();
    let storage = StateDir::resolve().context("resolve data directory")?;
    let instance = match Instance::claim(&storage, CLAIM_BUDGET)? {
        Claim::Won(instance) => instance,
        Claim::Running(running) if replace => {
            Instance::replace(&storage, &running.record, STOP_BUDGET)?
        }
        Claim::Running(running) => return Ok(report_running(&running)),
    };
    let hold = hold_instance(&storage).context("register this Caudra as running")?;
    let Served {
        params,
        storage,
        guards: ServedGuards {
            ephemeral_root,
            logging,
        },
    } = acp::prepare(None, cli, storage, setup::MODE_SERVE, started)?;
    let host = SharedHost(Mutex::new(Some(caudra_acp::host(params, storage))));

    let server = instance.serve(SocketAddr::new(bind, port), Arc::new(host))?;
    print_line(format_args!("{READY_LINE}\n{}", server.login_url()?));
    held_while_running(server.wait(), ephemeral_root, (logging, hold), held)?;
    print_line(STOPPED_LINE);
    Ok(ExitCode::SUCCESS)
}

/// Passes on how the server stopped. A stop that may have left sessions
/// running hands `guards`, every sign that this Caudra runs, to `held`,
/// which `main` drops after its last flush, so no migration can start under
/// those sessions while the process still runs. It leaves `ephemeral_root`
/// behind, since they may write to it until the process is gone, for the
/// next ephemeral start to remove. A clean stop lets both go.
fn held_while_running(
    stopped: Result<(), ServeError>,
    ephemeral_root: Option<EphemeralRoot>,
    guards: impl Any,
    held: &mut HeldToExit,
) -> Result<(), ServeError> {
    if sessions_may_run(&stopped) {
        if let Some(root) = ephemeral_root {
            root.leave_behind();
        }
        held.hold(guards);
    }
    stopped
}

fn report_running(running: &Running) -> ExitCode {
    let record = &running.record;
    println!(
        "{RUNNING_LINE}\n{}\n{}",
        running.login_url,
        pid_line(record.pid)
    );
    if record.version == VERSION {
        return ExitCode::SUCCESS;
    }
    eprintln!(
        "It runs Caudra {}, and this is Caudra {VERSION}. {OTHER_VERSION}",
        record.version
    );
    ExitCode::from(VERSION_MISMATCH)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::{self, Permissions};
    use std::io;
    use std::net::Ipv4Addr;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::thread;

    use caudra_storage::try_instance_lock;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    #[cfg(unix)]
    const PRIVATE_MODE: u32 = 0o700;

    const STOP_REFUSED: &str = "a session would not stop";
    const STOP_THREAD_FAILED: &str = "no thread to stop the sessions on";
    const LEFT_RUNNING: &str = "a session that did not stop ran without the signs that Caudra runs";
    const HELD_PAST_EXIT: &str = "the process kept a sign that Caudra runs after main let go";
    const REMOVED_UNDER_SESSIONS: &str =
        "the ephemeral root went while a session that did not stop could write to it";
    const LEFT_BEHIND: &str = "a clean stop left its ephemeral root behind";
    const NOT_A_SERVER: &str = "the state directory already had a server";
    const STOP_DEADLINE: Duration = Duration::from_secs(10);

    /// Stands in for a host whose sessions stop, or do not.
    struct Host {
        stops: bool,
    }

    impl HostSessions for Host {
        fn open_sessions(&self) -> Vec<OpenSession> {
            Vec::new()
        }
    }

    impl AcpConnector for Host {
        fn connect(&self, _input: AcpInput, _output: AcpOutput) {}

        fn shutdown(&self) -> Result<(), AcpStopError> {
            if self.stops {
                Ok(())
            } else {
                Err(STOP_REFUSED.into())
            }
        }
    }

    /// An ephemeral root under `parent`, without making this process
    /// ephemeral, and where it is.
    fn ephemeral_root(parent: &Path) -> (EphemeralRoot, PathBuf) {
        let (_, root) =
            StateDir::ephemeral_in(&StateDir::from_path(parent.to_owned()), parent).unwrap();
        let path = root.path().to_owned();
        (root, path)
    }

    /// Serves a state directory with `host`, asks it to stop as `caudra serve
    /// --replace` does, and returns how it stopped, what it left for `main`,
    /// its state directory, and where its ephemeral root was. The replace
    /// runs on a thread of its own and is never waited for, so a stop that
    /// keeps the serve lock costs the test no replace budget.
    fn stop_server(
        temp: &TempDir,
        host: Host,
    ) -> (Result<(), ServeError>, HeldToExit, StateDir, PathBuf) {
        #[cfg(unix)]
        fs::set_permissions(temp.path(), Permissions::from_mode(PRIVATE_MODE)).unwrap();
        let storage = StateDir::from_path(temp.path().to_owned());
        let (root, root_path) = ephemeral_root(temp.path());
        let hold = hold_instance(&storage).unwrap();
        let Claim::Won(instance) = Instance::claim(&storage, CLAIM_BUDGET).unwrap() else {
            panic!("{NOT_A_SERVER}");
        };
        let server = instance
            .serve(
                SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
                Arc::new(host),
            )
            .unwrap();
        let Claim::Running(running) = Instance::claim(&storage, CLAIM_BUDGET).unwrap() else {
            panic!("{NOT_A_SERVER}");
        };
        let replacing = storage.clone();
        thread::spawn(move || Instance::replace(&replacing, &running.record, STOP_BUDGET));
        let mut held = HeldToExit::default();
        let stopped = held_while_running(server.wait(), Some(root), hold, &mut held);
        (stopped, held, storage, root_path)
    }

    fn instances_held(storage: &StateDir) -> bool {
        try_instance_lock(storage).unwrap().is_none()
    }

    /// Whether a guard under `parent` outlives a server that stopped as
    /// `stopped` says until `main` lets go, and whether its ephemeral root
    /// outlives that.
    fn left_after(stopped: Result<(), ServeError>, parent: &Path) -> (bool, bool) {
        let guard = TempDir::new_in(parent).unwrap();
        let guard_path = guard.path().to_owned();
        let (root, root_path) = ephemeral_root(parent);
        let mut held = HeldToExit::default();
        let _passed_on = held_while_running(stopped, Some(root), guard, &mut held);
        let guard_kept = guard_path.exists();
        drop(held);
        assert!(!guard_path.exists(), "{HELD_PAST_EXIT}");
        (guard_kept, root_path.exists())
    }

    #[test]
    fn failed_stop_keeps_the_signs_of_a_running_caudra_and_leaves_its_state_behind() {
        let temp = TempDir::new().unwrap();

        let (stopped, held, storage, root) = stop_server(&temp, Host { stops: false });

        assert!(
            matches!(&stopped, Err(ServeError::AcpStop(error)) if error.to_string() == STOP_REFUSED),
            "{stopped:?}"
        );
        assert!(instances_held(&storage), "{LEFT_RUNNING}");
        drop(held);
        assert!(!instances_held(&storage), "{HELD_PAST_EXIT}");
        assert!(root.exists(), "{REMOVED_UNDER_SESSIONS}");
    }

    #[test]
    fn clean_stop_lets_every_guard_go() {
        let temp = TempDir::new().unwrap();

        let (stopped, _held, storage, root) = stop_server(&temp, Host { stops: true });

        assert!(stopped.is_ok(), "{stopped:?}");
        assert!(!instances_held(&storage));
        assert!(!root.exists(), "{LEFT_BEHIND}");
    }

    #[test_case(ServeError::Io(io::Error::other(STOP_THREAD_FAILED)); "a_stop_thread_that_never_started")]
    #[test_case(ServeError::AcpStop(STOP_REFUSED.into()); "sessions_that_refused_to_stop")]
    #[test_case(ServeError::AcpStopTimedOut { deadline: STOP_DEADLINE }; "sessions_still_stopping_at_the_deadline")]
    fn every_failed_stop_keeps_the_guards_until_exit_and_the_state_after(error: ServeError) {
        let temp = TempDir::new().unwrap();

        assert_eq!(
            left_after(Err(error), temp.path()),
            (true, true),
            "{REMOVED_UNDER_SESSIONS}"
        );
        assert_eq!(
            left_after(Ok(()), temp.path()),
            (false, false),
            "{LEFT_BEHIND}"
        );
    }
}
