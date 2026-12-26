//! `caudra serve sessions`: the session hosts that run new local chats,
//! through the running server, or for list and stop, straight from the
//! state directory when none runs.

use std::fmt::Write;
use std::process::ExitCode;
use std::time::Duration;

use caudra_serve::{
    HostAction, HostRequest, HostResults, HostState, Instance, ServeClient, ServeError,
    SessionHost, SessionHosts,
};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::{Context, eyre};
use serde_json::Value;

use crate::cli::SessionsAction;

const PROBE_BUDGET: Duration = Duration::from_secs(5);
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// A restart saves the session, waits for the old host to let go of it, and
/// for the new one to answer.
const ACTION_TIMEOUT: Duration = Duration::from_secs(120);
const NEEDS_SERVER: &str = "No Caudra server runs. Starting or restarting a session host needs one: start it with caudra serve, then run this command again.";
#[cfg(not(unix))]
const NO_SERVER: &str = "No Caudra server runs. Start one with caudra serve.";
const HOLDERS_OFF: &str = "No session hosts are running. To host local chats you start or resume on web or mobile, set [serve] session_holders = true in the global caudra.toml and restart caudra serve.";
const NO_HOSTS: &str = "No session host runs.";
const NEW_HOSTS_RUN: &str = ", new hosts run";

pub fn run(action: SessionsAction) -> Result<ExitCode> {
    let request = request(action);
    let storage = StateDir::resolve().context("resolve data directory")?;
    let answer = match Instance::probe(&storage, PROBE_BUDGET)? {
        Some(record) => {
            let timeout = if request.is_some() {
                ACTION_TIMEOUT
            } else {
                LIST_TIMEOUT
            };
            match ServeClient::new()?.session_hosts(&record, request.as_ref(), timeout) {
                Ok(answer) => answer,
                Err(ServeError::Refused { said, .. }) if !said.is_empty() => {
                    eprintln!("{said}");
                    return Ok(ExitCode::FAILURE);
                }
                Err(error) => return Err(error.into()),
            }
        }
        None if request
            .as_ref()
            .is_some_and(|request| request.action != HostAction::Stop) =>
        {
            eprintln!("{NEEDS_SERVER}");
            return Ok(ExitCode::FAILURE);
        }
        None => offline(&storage, request.clone())?,
    };
    match request {
        None => {
            println!("{}", host_lines(&serde_json::from_value(answer)?));
            Ok(ExitCode::SUCCESS)
        }
        Some(request) => Ok(report(request.action, &serde_json::from_value(answer)?)),
    }
}

fn request(action: SessionsAction) -> Option<HostRequest> {
    let (action, session, idle, force) = match action {
        SessionsAction::List => return None,
        SessionsAction::Start { id } => (HostAction::Start, Some(id), false, false),
        SessionsAction::Stop { id, idle, force } => (HostAction::Stop, id, idle, force),
        SessionsAction::Restart { id, idle, force } => (HostAction::Restart, id, idle, force),
    };
    Some(HostRequest {
        action,
        session,
        idle,
        force,
    })
}

#[cfg(unix)]
fn offline(storage: &StateDir, request: Option<HostRequest>) -> Result<Value> {
    super::session_holder::offline(storage, request).map_err(|reason| eyre!(reason))
}

#[cfg(not(unix))]
fn offline(_storage: &StateDir, _request: Option<HostRequest>) -> Result<Value> {
    Err(eyre!(NO_SERVER))
}

/// A line for each host, with its build beside the one a new host runs
/// when they differ.
fn host_lines(listed: &SessionHosts) -> String {
    if listed.hosts.is_empty() {
        return if listed.enabled {
            NO_HOSTS
        } else {
            HOLDERS_OFF
        }
        .to_owned();
    }
    listed
        .hosts
        .iter()
        .map(|host| host_line(host, &listed.build))
        .collect::<Vec<_>>()
        .join("\n")
}

fn host_line(host: &SessionHost, current_build: &str) -> String {
    let mut line = format!("{}  {}", host.session, state_name(host.state));
    if host.busy {
        line.push_str(", busy");
    }
    if let Some(pid) = host.pid {
        let _ = write!(line, "  pid {pid}");
    }
    if let Some(version) = &host.version {
        let _ = write!(line, "  Caudra {version}");
    }
    if let Some(build) = &host.build {
        let _ = write!(line, "  build {build}");
        if build != current_build {
            let _ = write!(line, "{NEW_HOSTS_RUN} {current_build}");
        }
    }
    line
}

fn state_name(state: HostState) -> &'static str {
    match state {
        HostState::Running => "running",
        HostState::Stopped => "stopped",
        HostState::Sleeping => "asleep until opened",
        HostState::Unavailable => "unavailable",
    }
}

/// Prints what became of each host `action` reached, and fails when one
/// refused.
fn report(action: HostAction, answer: &HostResults) -> ExitCode {
    let (verb, done) = match action {
        HostAction::Start => ("start", "started"),
        HostAction::Stop => ("stop", "stopped"),
        HostAction::Restart => ("restart", "restarted on the current build"),
    };
    if answer.results.is_empty() {
        println!("No idle session host to {verb}.");
        return ExitCode::SUCCESS;
    }
    let mut refused = false;
    for result in &answer.results {
        match &result.error {
            None => println!("{}: {done}", result.session),
            Some(error) => {
                refused = true;
                eprintln!("{}: {error}", result.session);
            }
        }
    }
    if refused {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use caudra_serve::{HostAction, HostRequest, HostState, SessionHost, SessionHosts};
    use caudra_storage::id::SessionId;
    use clap::Parser;
    use test_case::test_case;

    use super::{HOLDERS_OFF, NEW_HOSTS_RUN, NO_HOSTS, host_line, host_lines, request};
    use crate::cli::{Cli, Command, ServeAction};

    const BUILD: &str = "a1b2c3";
    const OTHER_BUILD: &str = "d4e5f6";

    fn parsed(args: &[&str]) -> Option<HostRequest> {
        let cli =
            Cli::try_parse_from([&["caudra", "serve", "sessions"][..], args].concat()).unwrap();
        let Some(Command::Serve {
            action: Some(ServeAction::Sessions { action }),
            ..
        }) = cli.command
        else {
            panic!("not a sessions command");
        };
        request(action)
    }

    fn host(build: &str) -> SessionHost {
        SessionHost {
            session: SessionId::generate(),
            state: HostState::Running,
            busy: false,
            pid: None,
            build: Some(build.to_owned()),
            version: None,
            generation: None,
        }
    }

    #[test_case(&["stop", "--idle"], HostAction::Stop ; "stop_idle")]
    #[test_case(&["restart", "--idle"], HostAction::Restart ; "restart_idle")]
    fn idle_asks_for_every_idle_host(args: &[&str], action: HostAction) {
        assert_eq!(
            parsed(args),
            Some(HostRequest {
                action,
                session: None,
                idle: true,
                force: false,
            })
        );
    }

    #[test_case("start" ; "start")]
    #[test_case("stop" ; "stop")]
    #[test_case("restart" ; "restart")]
    fn an_id_asks_for_its_host_alone(command: &str) {
        let session = SessionId::generate();

        let asked = parsed(&[command, &session.to_string()]).unwrap();

        assert_eq!((asked.session, asked.idle), (Some(session), false));
        assert_eq!(asked.check(), Ok(()));
    }

    #[test_case("stop" ; "stop")]
    #[test_case("restart" ; "restart")]
    fn force_reaches_the_host_of_one_session(command: &str) {
        let asked = parsed(&[command, &SessionId::generate().to_string(), "--force"]).unwrap();

        assert!(asked.force);
        assert_eq!(asked.check(), Ok(()));
        assert!(
            Cli::try_parse_from(["caudra", "serve", "sessions", command, "--idle", "--force"])
                .is_err()
        );
    }

    #[test_case("stop", false, false ; "stop_without_a_target")]
    #[test_case("restart", true, true ; "restart_with_both_targets")]
    #[test_case("start", false, true ; "start_idle")]
    fn a_command_without_exactly_one_target_is_refused(command: &str, id: bool, idle: bool) {
        let session = SessionId::generate().to_string();
        let mut args = vec!["caudra", "serve", "sessions", command];
        args.extend(id.then_some(session.as_str()));
        args.extend(idle.then_some("--idle"));

        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn list_asks_for_nothing_to_change() {
        assert_eq!(parsed(&["list"]), None);
    }

    #[test_case(BUILD, false ; "current_build")]
    #[test_case(OTHER_BUILD, true ; "older_build")]
    fn a_host_on_another_build_names_the_current_one(build: &str, named: bool) {
        let line = host_line(&host(build), BUILD);

        assert_eq!(line.ends_with(&format!("{NEW_HOSTS_RUN} {BUILD}")), named);
    }

    #[test_case(true, NO_HOSTS ; "on")]
    #[test_case(false, HOLDERS_OFF ; "off")]
    fn no_hosts_says_whether_new_chats_get_one(enabled: bool, said: &str) {
        let listed = SessionHosts {
            enabled,
            build: BUILD.to_owned(),
            hosts: Vec::new(),
        };

        assert_eq!(host_lines(&listed), said);
    }
}
