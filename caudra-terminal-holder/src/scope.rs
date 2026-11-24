//! Holders in a systemd scope of their own. A service's processes all live
//! in its control group, which systemd kills when the service stops or
//! restarts, setsid or not. A transient scope is a control group of its
//! own, which outlives the server while any holder in it runs.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};

const CGROUP_FILE: &str = "/proc/self/cgroup";
/// The control group hierarchy id cgroup v2 lists its single hierarchy under.
const UNIFIED_HIERARCHY: &str = "0";
/// systemd's own hierarchy on cgroup v1.
const SYSTEMD_HIERARCHY: &str = "name=systemd";
const SERVICE_SUFFIX: &str = ".service";
const USER_MANAGER_PREFIX: &str = "user@";

const SYSTEMD_RUN: &str = "systemd-run";
const PATH_VARIABLE: &str = "PATH";
/// What `systemd-run` needs to reach the service manager.
const BUS_VARIABLES: [&str; 2] = ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"];
const USER_FLAG: &str = "--user";
const SCOPE_FLAGS: [&str; 3] = ["--scope", "--collect", "--quiet"];
const UNIT_FLAG: &str = "--unit=";
const UNIT_PREFIX: &str = "caudra-terminals";
const SCOPE_SUFFIX: &str = ".scope";
const END_OF_OPTIONS: &str = "--";

/// The systemd instance whose service this process runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    User,
    System,
}

/// How to start a process in a transient systemd scope.
#[derive(Clone, Debug)]
pub struct Scope {
    manager: Manager,
    systemd_run: PathBuf,
    bus: Vec<(OsString, OsString)>,
}

impl Scope {
    /// A scope of `manager`'s, which `systemd_run` starts, reaching the
    /// manager through this process's bus variables.
    pub fn new(manager: Manager, systemd_run: PathBuf) -> Self {
        let bus = BUS_VARIABLES
            .iter()
            .filter_map(|name| Some((OsString::from(name), env::var_os(name)?)))
            .collect();
        Self {
            manager,
            systemd_run,
            bus,
        }
    }

    /// A scope when this process runs in a systemd service and
    /// `systemd-run` is on `PATH`, else `None`: no service manager kills
    /// what it forks, or none can start a scope.
    pub fn detect() -> Option<Self> {
        let manager = service_manager(&fs::read_to_string(CGROUP_FILE).ok()?)?;
        let systemd_run = find_program(SYSTEMD_RUN, &env::var_os(PATH_VARIABLE)?)?;
        Some(Self::new(manager, systemd_run))
    }

    pub fn manager(&self) -> Manager {
        self.manager
    }

    /// A command that runs `program` in a new scope, which systemd removes
    /// once its last process ended. `tag` tells apart the scopes this
    /// process starts. The environment holds only what `systemd-run` needs,
    /// and the program gets it too.
    pub fn command(&self, program: &Path, tag: &str) -> Command {
        let mut command = Command::new(&self.systemd_run);
        if self.manager == Manager::User {
            command.arg(USER_FLAG);
        }
        command
            .args(SCOPE_FLAGS)
            .arg(format!(
                "{UNIT_FLAG}{UNIT_PREFIX}-{}-{tag}{SCOPE_SUFFIX}",
                process::id()
            ))
            .arg(END_OF_OPTIONS)
            .arg(program)
            .env_clear()
            .envs(self.bus.iter().map(|(name, value)| (name, value)));
        command
    }
}

/// The manager whose service a process runs in, from its `/proc/<pid>/cgroup`:
/// the unit its control group is named after is a service. The cgroup v2
/// line wins over systemd's cgroup v1 hierarchy.
fn service_manager(cgroup: &str) -> Option<Manager> {
    let hierarchies = cgroup.lines().filter_map(|line| {
        let mut fields = line.splitn(3, ':');
        Some((fields.next()?, fields.next()?, fields.next()?))
    });
    let (_, _, path) = hierarchies
        .clone()
        .find(|(id, controllers, _)| *id == UNIFIED_HIERARCHY && controllers.is_empty())
        .or_else(|| {
            hierarchies
                .clone()
                .find(|(_, controllers, _)| *controllers == SYSTEMD_HIERARCHY)
        })?;
    let mut units = path.split('/').filter(|unit| !unit.is_empty());
    if !units.next_back()?.ends_with(SERVICE_SUFFIX) {
        return None;
    }
    let under_user_manager =
        units.any(|unit| unit.starts_with(USER_MANAGER_PREFIX) && unit.ends_with(SERVICE_SUFFIX));
    Some(if under_user_manager {
        Manager::User
    } else {
        Manager::System
    })
}

fn find_program(name: &str, path: &OsStr) -> Option<PathBuf> {
    env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::path::Path;
    use std::process;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{Manager, SYSTEMD_RUN, Scope, find_program, service_manager};

    const USER_SERVICE: &str =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/caudra-serve.service\n";
    const PROGRAM: &str = "/opt/caudra/bin/caudra";
    const TAG: &str = "a1b2";

    #[test_case(USER_SERVICE, Some(Manager::User) ; "user_service")]
    #[test_case("0::/system.slice/caudra.service\n", Some(Manager::System) ; "system_service")]
    #[test_case("0::/user.slice/user-1000.slice/user@1000.service/app.slice/tmux.service\n", Some(Manager::User) ; "started_in_another_user_service")]
    #[test_case("0::/user.slice/user-1000.slice/session-3.scope\n", None ; "login_session")]
    #[test_case("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.gnome.Terminal.slice/vte-spawn-1.scope\n", None ; "terminal_tab")]
    #[test_case("0::/\n", None ; "container_root")]
    #[test_case("", None ; "no_cgroups")]
    #[test_case("12:pids:/system.slice/docker.service\n1:name=systemd:/user.slice/user-1000.slice/user@1000.service/caudra-serve.service\n", Some(Manager::User) ; "cgroup_v1")]
    #[test_case("1:name=systemd:/system.slice/caudra.service\n0::/user.slice/user-1000.slice/session-2.scope\n", None ; "unified_line_wins")]
    fn service_manager_names_the_manager_whose_service_this_is(
        cgroup: &str,
        expected: Option<Manager>,
    ) {
        assert_eq!(service_manager(cgroup), expected);
    }

    #[test_case(Manager::User, &["--user", "--scope"] ; "user")]
    #[test_case(Manager::System, &["--scope"] ; "system")]
    fn command_runs_the_program_in_a_collected_scope(manager: Manager, leading: &[&str]) {
        let scope = Scope::new(manager, SYSTEMD_RUN.into());
        let command = scope.command(Path::new(PROGRAM), TAG);
        let args: Vec<&OsStr> = command.get_args().collect();
        let unit = format!("--unit=caudra-terminals-{}-{TAG}.scope", process::id());
        let expected: Vec<&str> = leading
            .iter()
            .copied()
            .chain(["--collect", "--quiet", unit.as_str(), "--", PROGRAM])
            .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn find_program_takes_the_first_absolute_match() {
        let temp = TempDir::new().unwrap();
        let [first, second] = ["first", "second"].map(|name| temp.path().join(name));
        for dir in [&first, &second] {
            fs::create_dir(dir).unwrap();
            fs::write(dir.join(SYSTEMD_RUN), "").unwrap();
        }
        let path = format!("relative:{}:{}", first.display(), second.display());
        assert_eq!(
            find_program(SYSTEMD_RUN, path.as_ref()),
            Some(first.join(SYSTEMD_RUN))
        );
        assert_eq!(find_program("missing", path.as_ref()), None);
    }
}
