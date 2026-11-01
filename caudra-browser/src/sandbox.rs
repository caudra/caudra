//! Whether Chromium's sandbox can run on this machine, and whether the browser may start without
//! it. The agent drives this browser to arbitrary pages, so it runs unsandboxed only when the user
//! opts in with `[browser] allow_unsandboxed`.

use std::sync::OnceLock;

/// Defines a cause and the refusal that names it, from one phrase.
macro_rules! blocker {
    ($cause:ident, $refusal:ident, $why:literal, $fix:literal) => {
        pub const $cause: &str = $why;
        pub const $refusal: &str = concat!(
            "Chromium's sandbox cannot run here because ",
            $why,
            ". ",
            $fix,
            ", or set `allow_unsandboxed = true` under `[browser]` in the global caudra.toml to run \
             the browser without it."
        );
    };
}

blocker!(
    ROOT,
    ROOT_REFUSAL,
    "Caudra runs as root",
    "Run Caudra as another user"
);
blocker!(
    APPARMOR,
    APPARMOR_REFUSAL,
    "AppArmor restricts unprivileged user namespaces",
    "Give the browser an AppArmor profile that allows them"
);
blocker!(
    USER_NAMESPACES,
    USER_NAMESPACES_REFUSAL,
    "this system does not allow unprivileged user namespaces",
    "Allow them, in a container through its seccomp profile"
);

/// Why Chromium's sandbox cannot run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SandboxBlocker {
    #[error("{ROOT_REFUSAL}")]
    Root,
    #[error("{APPARMOR_REFUSAL}")]
    AppArmor,
    #[error("{USER_NAMESPACES_REFUSAL}")]
    UserNamespaces,
}

impl SandboxBlocker {
    pub fn cause(self) -> &'static str {
        match self {
            Self::Root => ROOT,
            Self::AppArmor => APPARMOR,
            Self::UserNamespaces => USER_NAMESPACES,
        }
    }
}

/// What keeps the sandbox from running, and whether the user lets the browser start without it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    pub blocker: Option<SandboxBlocker>,
    pub allow_unsandboxed: bool,
}

impl Sandbox {
    /// This machine's blocker, probed once per process.
    pub fn of_this_machine(allow_unsandboxed: bool) -> Self {
        static PROBED: OnceLock<Option<SandboxBlocker>> = OnceLock::new();
        Self {
            blocker: *PROBED.get_or_init(probe),
            allow_unsandboxed,
        }
    }

    /// The blocker Chromium runs without its sandbox for, or the one that keeps it from starting.
    pub fn unsandboxed(&self) -> Result<Option<SandboxBlocker>, SandboxBlocker> {
        match self.blocker {
            Some(blocker) if !self.allow_unsandboxed => Err(blocker),
            blocker => Ok(blocker),
        }
    }
}

/// The first fact that keeps the sandbox from running. `user_namespaces` runs only when nothing
/// else does.
#[cfg(any(target_os = "linux", test))]
fn first_blocker(
    root: bool,
    apparmor_restricts_userns: bool,
    user_namespaces: impl FnOnce() -> bool,
) -> Option<SandboxBlocker> {
    if root {
        Some(SandboxBlocker::Root)
    } else if apparmor_restricts_userns {
        Some(SandboxBlocker::AppArmor)
    } else if !user_namespaces() {
        Some(SandboxBlocker::UserNamespaces)
    } else {
        None
    }
}

/// Chromium refuses to sandbox itself as root, and its sandbox needs unprivileged user
/// namespaces, which AppArmor on Ubuntu 23.10 and later, and the seccomp profile of many
/// containers, forbid.
#[cfg(target_os = "linux")]
fn probe() -> Option<SandboxBlocker> {
    use std::fs;
    use std::process::{Command, Stdio};

    const APPARMOR_USERNS: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
    const RESTRICTED: &str = "1";
    // SAFETY: geteuid has no preconditions and cannot fail.
    let root = unsafe { libc::geteuid() } == 0;
    let apparmor =
        fs::read_to_string(APPARMOR_USERNS).is_ok_and(|value| value.trim() == RESTRICTED);
    first_blocker(root, apparmor, || {
        Command::new("unshare")
            .args(["--user", "--map-root-user", "true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

#[cfg(not(target_os = "linux"))]
fn probe() -> Option<SandboxBlocker> {
    None
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        APPARMOR_REFUSAL, ROOT_REFUSAL, SandboxBlocker, USER_NAMESPACES_REFUSAL, first_blocker,
    };

    #[test_case(true, true, false, Some(SandboxBlocker::Root) ; "root_comes_first")]
    #[test_case(false, true, false, Some(SandboxBlocker::AppArmor) ; "apparmor_before_namespaces")]
    #[test_case(false, false, false, Some(SandboxBlocker::UserNamespaces) ; "namespaces_that_fail")]
    #[test_case(false, false, true, None ; "nothing_blocks")]
    fn the_first_blocker_names_the_cause(
        root: bool,
        apparmor: bool,
        user_namespaces: bool,
        expected: Option<SandboxBlocker>,
    ) {
        assert_eq!(first_blocker(root, apparmor, || user_namespaces), expected);
    }

    #[test]
    fn namespaces_are_not_tried_once_something_blocks() {
        assert_eq!(
            first_blocker(true, false, || unreachable!()),
            Some(SandboxBlocker::Root)
        );
    }

    #[test_case(SandboxBlocker::Root, ROOT_REFUSAL ; "root")]
    #[test_case(SandboxBlocker::AppArmor, APPARMOR_REFUSAL ; "apparmor")]
    #[test_case(SandboxBlocker::UserNamespaces, USER_NAMESPACES_REFUSAL ; "user_namespaces")]
    fn each_blocker_has_its_own_refusal(blocker: SandboxBlocker, refusal: &str) {
        assert_eq!(blocker.to_string(), refusal);
    }
}
