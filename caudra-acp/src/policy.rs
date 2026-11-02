//! What a connection from a hub across a link may do with this host's
//! sessions, which the host checks before it starts one or changes its
//! permission mode. Every other connection is held to nothing more.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol_schema::v1::Error as AcpError;
use caudra_agent::permissions::PermissionManager;
use caudra_storage::sessions::PermissionMode;

use crate::errors::{invalid_target, policy_denied, tui_directory};
use crate::lifecycle::StartRequest;
use crate::methods;

pub(crate) const NEW_SESSIONS_OFF: &str = "this machine lets a hub reach only the sessions it \
     already runs, since [link] allow_new_sessions is off";
pub(crate) const OUTSIDE_ROOTS: &str =
    "is outside every directory [link] roots lets a hub start sessions in";
pub(crate) const ABOVE_CAP: &str = "is above the permission mode [link] max_permission_mode \
     lets a hub use on this machine";

#[derive(Clone)]
pub struct RemotePolicy {
    pub connection: ConnectionPolicy,
    pub paused: bool,
    pub enabled: bool,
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
    /// A TUI opens native tabs only in its resolved process directory.
    pub tui_cwd: Option<PathBuf>,
    pub max_permission_mode: PermissionMode,
}

impl ConnectionPolicy {
    /// Refuses a start that makes a new session while that is off, or that
    /// runs outside every root once its directory's symlinks are resolved.
    /// Blocks on the file system.
    pub(crate) fn admit(&self, request: &StartRequest) -> Result<(), AcpError> {
        let creates = matches!(request, StartRequest::New(_) | StartRequest::Fork { .. });
        if creates {
            return self.admit_new(request.cwd());
        }
        self.admit_cwd(request.cwd())
    }

    pub(crate) fn admit_new(&self, cwd: &Path) -> Result<(), AcpError> {
        if !self.allow_new_sessions {
            return Err(policy_denied(NEW_SESSIONS_OFF));
        }
        if let Some(served) = &self.tui_cwd
            && !cwd.canonicalize().is_ok_and(|cwd| cwd == *served)
        {
            return Err(tui_directory(served));
        }
        self.admit_cwd(cwd)
    }

    fn admit_cwd(&self, cwd: &Path) -> Result<(), AcpError> {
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

    /// Lowers a session's mode to the cap when it starts above it, as the
    /// node's own config or flags may have it.
    pub(crate) fn cap(&self, permissions: &PermissionManager) {
        if self.admit_mode(&permissions.mode()).is_err() {
            permissions.set_session_mode(Some(self.max_permission_mode.clone()));
        }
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

    use super::{ABOVE_CAP, ConnectionPolicy, NEW_SESSIONS_OFF, OUTSIDE_ROOTS};
    use crate::errors::{TUI_DIRECTORY, TUI_DIRECTORY_KIND};
    use crate::lifecycle::StartRequest;
    use crate::test_support::permission_manager;

    const ROOT: &str = "root";
    const ELSEWHERE: &str = "elsewhere";
    const INSIDE: &str = "root/project";
    const LINK: &str = "root/escape";
    const TRAVERSAL: &str = "root/project/../../elsewhere";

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
                tui_cwd: None,
                max_permission_mode: PermissionMode::Auto,
            }
        }
    }

    fn new_in(cwd: &Path) -> StartRequest {
        StartRequest::New(NewSessionRequest::new(cwd))
    }

    #[test]
    fn a_new_session_inside_a_root_starts() {
        let tree = Tree::new();

        assert!(tree.policy(true).admit(&new_in(&tree.path(INSIDE))).is_ok());
    }

    #[test_case(ROOT, true; "process_directory")]
    #[test_case(INSIDE, false; "child_directory")]
    #[test_case(ELSEWHERE, false; "outside_directory")]
    #[cfg_attr(unix, test_case(LINK, false; "symlink_out"))]
    fn a_tui_opens_only_in_its_process_directory(cwd: &str, allowed: bool) {
        let tree = Tree::new();
        let mut policy = tree.policy(true);
        let served = tree.path(ROOT).canonicalize().unwrap();
        policy.tui_cwd = Some(served.clone());
        let result = policy.admit_new(&tree.path(cwd));
        assert_eq!(result.is_ok(), allowed);
        if let Err(error) = result {
            assert_eq!(
                error.message,
                format!("{TUI_DIRECTORY} {}", served.display())
            );
            let data = error.data.unwrap();
            assert_eq!(data["kind"], TUI_DIRECTORY_KIND);
            assert_eq!(data["cwd"], served.to_str().unwrap());
        }
    }

    #[test_case(true; "configured_roots_include_cwd")]
    #[test_case(false; "configured_roots_exclude_cwd")]
    fn a_tui_directory_still_requires_an_allowed_root(included: bool) {
        let tree = Tree::new();
        let mut policy = tree.policy(true);
        let cwd = tree.path(ROOT).canonicalize().unwrap();
        policy.tui_cwd = Some(cwd.clone());
        if !included {
            policy.roots.clear();
        }
        assert_eq!(policy.admit_new(&cwd).is_ok(), included);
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
