//! What a connection from a hub across a link may do with this host's
//! sessions, which the host checks before it starts one or changes its
//! permission mode. Every other connection is held to nothing more.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol_schema::v1::Error as AcpError;
use caudra_agent::permissions::PermissionManager;
use caudra_storage::sessions::PermissionMode;

use crate::errors::{PAUSED, invalid_target, policy_denied};
use crate::lifecycle::StartRequest;
use crate::methods;

pub(crate) const NEW_SESSIONS_OFF: &str = "this machine lets a hub reach only the sessions it \
     already runs, since its link limits turn new sessions off";
pub(crate) const OUTSIDE_ROOTS: &str =
    "is outside every root its link limits let a hub start sessions in";
pub(crate) const ABOVE_CAP: &str = "is above the highest permission mode the link limits \
     let a hub use on this machine";
pub(crate) const REMOTE_CONTROL_OFF: &str = "Remote control is off in this process";
/// Why a hub may not ask what runs code on this machine, after what it asked.
pub(crate) const RUNS_CODE: &str = "runs code on this machine, which a hub may ask only when \
     the link limits let its sessions run shell commands unasked: max_permission_mode auto or yolo";
/// The mode in which a session runs shell commands without asking first.
const RUNS_SHELL_UNASKED: PermissionMode = PermissionMode::Auto;

#[derive(Clone)]
pub struct RemotePolicy {
    pub connection: ConnectionPolicy,
    pub paused: bool,
    pub enabled: bool,
}

impl RemotePolicy {
    /// Refuses a native client of a session running in `mode` while remote control is off or
    /// paused, or while `mode` is above the cap, as a session a TUI started with `--yolo` runs.
    /// The client reaches the session at the intersection of the node's policy and its own
    /// grant, so nothing on the client's side raises the cap.
    pub fn admit_native(&self, mode: &PermissionMode) -> Result<(), String> {
        if !self.enabled {
            return Err(REMOTE_CONTROL_OFF.to_owned());
        }
        if self.paused {
            return Err(PAUSED.to_owned());
        }
        self.connection
            .admit_mode(mode)
            .map_err(|refused| refused.message)
    }
}

pub type PolicySource = Arc<dyn Fn() -> RemotePolicy + Send + Sync>;

/// What a hub's connection may do: start sessions only when
/// `allow_new_sessions`, each in one of `roots`, and run any session it
/// starts or changes in at most `max_permission_mode`.
#[derive(Clone, Debug)]
pub struct ConnectionPolicy {
    pub allow_new_sessions: bool,
    /// Each resolved, symlinks and all, as a session's directory is before
    /// it is judged.
    pub roots: Vec<PathBuf>,
    pub max_permission_mode: PermissionMode,
}

impl ConnectionPolicy {
    /// Refuses a start that makes a new session while that is off, or that
    /// runs outside every root once its directory's symlinks are resolved.
    /// Blocks on the file system.
    pub(crate) fn admit(&self, request: &StartRequest) -> Result<(), AcpError> {
        let creates = matches!(
            request,
            StartRequest::New(_)
                | StartRequest::Fork { .. }
                | StartRequest::LiveFork(_)
                | StartRequest::Agent(_)
        );
        if creates {
            return self.admit_new(request.cwd());
        }
        self.admit_cwd(request.cwd())
    }

    pub(crate) fn admit_new(&self, cwd: &Path) -> Result<(), AcpError> {
        if !self.allow_new_sessions {
            return Err(policy_denied(NEW_SESSIONS_OFF));
        }
        self.admit_cwd(cwd)
    }

    pub(crate) fn admit_cwd(&self, cwd: &Path) -> Result<(), AcpError> {
        if !self.holds(cwd) {
            return Err(policy_denied(&format!("{} {OUTSIDE_ROOTS}", cwd.display())));
        }
        Ok(())
    }

    /// Refuses `mode` when it is above the cap, saying so.
    pub(crate) fn admit_mode(&self, mode: &PermissionMode) -> Result<(), AcpError> {
        if authority(mode) <= authority(&self.max_permission_mode) {
            return Ok(());
        }
        Err(invalid_target(&format!(
            "{} {ABOVE_CAP}, {}",
            methods::permission_mode_id(mode),
            methods::permission_mode_id(&self.max_permission_mode)
        )))
    }

    /// Refuses `action`, which runs code on this machine, unless the cap lets the hub's
    /// sessions run shell commands unasked. Only the cap counts, never the mode a session runs
    /// in, so a session started with `--yolo` raises nothing.
    pub(crate) fn admit_code(&self, action: &str) -> Result<(), String> {
        if authority(&self.max_permission_mode) >= authority(&RUNS_SHELL_UNASKED) {
            return Ok(());
        }
        Err(format!("{action} {RUNS_CODE}"))
    }

    /// Lowers a session's mode to the cap when it starts above it, as the
    /// node's own config or flags may have it.
    pub(crate) fn cap(&self, permissions: &PermissionManager) {
        if self.admit_mode(&permissions.mode()).is_err() {
            permissions.set_session_mode(Some(self.max_permission_mode.clone()));
        }
    }

    /// Whether `path`, its links already resolved, lies in one of the roots.
    pub(crate) fn shows(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }

    fn holds(&self, cwd: &Path) -> bool {
        cwd.canonicalize()
            .is_ok_and(|cwd| self.roots.iter().any(|root| cwd.starts_with(root)))
    }
}

fn authority(mode: &PermissionMode) -> u8 {
    match mode {
        PermissionMode::Ask => 0,
        PermissionMode::Auto => 1,
        PermissionMode::Yolo => 2,
    }
}

pub(crate) fn capped_mode(current: PermissionMode, cap: &PermissionMode) -> PermissionMode {
    if authority(&current) > authority(cap) {
        cap.clone()
    } else {
        current
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use agent_client_protocol_schema::v1::NewSessionRequest;
    use caudra_storage::sessions::PermissionMode;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        ABOVE_CAP, ConnectionPolicy, NEW_SESSIONS_OFF, OUTSIDE_ROOTS, REMOTE_CONTROL_OFF,
        RUNS_CODE, RemotePolicy,
    };
    use crate::errors::PAUSED;
    use crate::lifecycle::StartRequest;
    use crate::test_support::permission_manager;

    const ROOT: &str = "root";
    const ELSEWHERE: &str = "elsewhere";
    const INSIDE: &str = "root/project";
    const LINK: &str = "root/escape";
    const TRAVERSAL: &str = "root/project/../../elsewhere";
    const RUNS_AN_AUTOMATION: &str = "Trusting automation review";

    struct Tree(TempDir);

    impl Tree {
        fn new() -> Self {
            let tree = Self(TempDir::new().unwrap());
            for directory in [INSIDE, ELSEWHERE] {
                fs::create_dir_all(tree.path(directory)).unwrap();
            }
            #[cfg(unix)]
            symlink(tree.path(ELSEWHERE), tree.path(LINK)).unwrap();
            tree
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.0.path().join(relative)
        }

        fn policy(&self, allow_new_sessions: bool) -> ConnectionPolicy {
            ConnectionPolicy {
                allow_new_sessions,
                roots: vec![self.path(ROOT).canonicalize().unwrap()],
                max_permission_mode: PermissionMode::Auto,
            }
        }
    }

    fn new_in(cwd: &Path) -> StartRequest {
        StartRequest::New(NewSessionRequest::new(cwd))
    }

    #[test_case(ROOT ; "the_root")]
    #[test_case(INSIDE ; "a_directory_inside_it")]
    fn a_new_session_inside_a_root_starts(cwd: &str) {
        let tree = Tree::new();

        assert!(tree.policy(true).admit(&new_in(&tree.path(cwd))).is_ok());
    }

    #[test]
    fn no_new_session_starts_while_that_is_off() {
        let tree = Tree::new();

        let refused = tree
            .policy(false)
            .admit(&new_in(&tree.path(INSIDE)))
            .unwrap_err();

        assert_eq!(refused.message, NEW_SESSIONS_OFF);
    }

    #[test_case(ELSEWHERE ; "outside")]
    #[test_case(TRAVERSAL ; "traversal")]
    #[cfg_attr(unix, test_case(LINK ; "symlink_out"))]
    fn a_session_outside_every_root_is_refused(cwd: &str) {
        let tree = Tree::new();

        let refused = tree
            .policy(true)
            .admit(&new_in(&tree.path(cwd)))
            .unwrap_err();

        assert!(
            refused.message.ends_with(OUTSIDE_ROOTS),
            "{}",
            refused.message
        );
    }

    #[test_case(PermissionMode::Ask, true ; "ask")]
    #[test_case(PermissionMode::Auto, true ; "auto")]
    #[test_case(PermissionMode::Yolo, false ; "yolo")]
    fn modes_above_the_cap_are_refused_with_the_reason(mode: PermissionMode, admitted: bool) {
        let tree = Tree::new();

        let checked = tree.policy(true).admit_mode(&mode);

        assert_eq!(checked.is_ok(), admitted);
        if let Err(refused) = checked {
            assert!(refused.message.contains(ABOVE_CAP), "{}", refused.message);
        }
    }

    #[test_case(PermissionMode::Yolo, PermissionMode::Auto ; "yolo_above_auto")]
    #[test_case(PermissionMode::Yolo, PermissionMode::Ask ; "yolo_above_ask")]
    #[test_case(PermissionMode::Auto, PermissionMode::Ask ; "auto_above_ask")]
    fn yolo_never_raises_the_cap(running: PermissionMode, cap: PermissionMode) {
        let tree = Tree::new();
        let policy = RemotePolicy {
            connection: ConnectionPolicy {
                max_permission_mode: cap.clone(),
                ..tree.policy(true)
            },
            paused: false,
            enabled: true,
        };

        let refused = policy.admit_native(&running).unwrap_err();

        assert!(refused.contains(ABOVE_CAP), "{refused}");
        assert_eq!(policy.admit_native(&cap), Ok(()));
    }

    /// What runs code on the host takes a link whose cap lets its sessions run shell commands
    /// unasked. The cap alone decides, so a session running `--yolo` raises nothing.
    #[test_case(PermissionMode::Ask, false ; "ask")]
    #[test_case(PermissionMode::Auto, true ; "auto")]
    #[test_case(PermissionMode::Yolo, true ; "yolo")]
    fn code_runs_only_under_a_cap_that_runs_shell_commands(cap: PermissionMode, admitted: bool) {
        let tree = Tree::new();
        let policy = ConnectionPolicy {
            max_permission_mode: cap,
            ..tree.policy(true)
        };

        let checked = policy.admit_code(RUNS_AN_AUTOMATION);

        let refused = format!("{RUNS_AN_AUTOMATION} {RUNS_CODE}");
        assert_eq!(checked, if admitted { Ok(()) } else { Err(refused) });
    }

    #[test_case(false, true, REMOTE_CONTROL_OFF ; "off")]
    #[test_case(true, true, PAUSED ; "paused")]
    fn no_native_client_reaches_a_session_while_remote_control_is(
        enabled: bool,
        paused: bool,
        why: &str,
    ) {
        let tree = Tree::new();
        let policy = RemotePolicy {
            connection: tree.policy(true),
            paused,
            enabled,
        };

        assert_eq!(
            policy.admit_native(&PermissionMode::Ask),
            Err(why.to_owned())
        );
    }

    #[test_case(PermissionMode::Yolo, PermissionMode::Auto ; "yolo_is_lowered")]
    #[test_case(PermissionMode::Ask, PermissionMode::Ask ; "ask_stays")]
    fn a_session_started_above_the_cap_runs_at_it(started: PermissionMode, runs: PermissionMode) {
        let tree = Tree::new();
        let permissions = permission_manager();
        permissions.set_session_mode(Some(started));

        tree.policy(true).cap(&permissions);

        assert_eq!(permissions.mode(), runs);
    }
}
