//! Whether programs that run as a computer's user can become root. Caudra's images let the user
//! run `sudo` without a password. A restricted computer remounts every filesystem `nosuid` at
//! each boot, before any of the user's programs start, so `sudo`, `su` and every other
//! set-user-ID program or file capability stops granting anything.

use std::collections::HashSet;
use std::sync::{MutexGuard, PoisonError};

use caudra_storage::computers::{ComputerKind, Lifecycle};
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};

#[cfg(debug_assertions)]
use super::Command;
use super::guest::root_script;
use super::{
    Computer, ComputerSettings, Computers, ExecSpec, ROOT_USER, RegistryError, decode, runtime,
};
use crate::catalog::ImageCapabilities;

const RESTRICT_SCRIPT: &str = include_str!("../../../computer-images/restrict-admin.sh");
const RESTRICT_ARGV0: &str = "caudra-restrict-admin";
pub(super) const RESTRICT_FAILED: &str = "administrator access could not be restricted. The image needs `mount`, and its user must exist and must not be root";
pub(super) const NEEDS_USER: &str = "restricting administrator access needs an image that runs its programs as a user other than root";
pub(super) const FROM_VERSION: &str =
    "this computer takes its administrator access from its template version";
pub(super) const STOP_FIRST: &str = "stop the computer before changing its administrator access";

/// Whether programs running as a computer's user may become root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminAccess {
    /// Caudra changes nothing: the user can become root however the image allows. Caudra's
    /// images allow `sudo` without a password.
    #[default]
    Allowed,
    /// No set-user-ID program or file capability grants anything inside the computer.
    Restricted,
}

impl AdminAccess {
    pub fn restricted_if(restrict: bool) -> Self {
        if restrict {
            Self::Restricted
        } else {
            Self::Allowed
        }
    }

    pub fn is_allowed(&self) -> bool {
        *self == Self::Allowed
    }

    /// Whether a boot of a computer of `kind` restricts it. A template draft never restricts
    /// itself: its setting passes to the versions sealed from it.
    pub(super) fn restricts(self, kind: ComputerKind) -> bool {
        self == Self::Restricted && kind != ComputerKind::Draft
    }

    pub(super) fn check(self, capabilities: &ImageCapabilities) -> Result<(), RegistryError> {
        match (self, capabilities.user.as_deref()) {
            (Self::Restricted, None | Some(ROOT_USER)) => {
                Err(RegistryError::Invalid(NEEDS_USER.to_owned()))
            }
            _ => Ok(()),
        }
    }
}

pub(crate) fn restrict_spec(user: &str) -> ExecSpec {
    root_script(RESTRICT_SCRIPT, &[RESTRICT_ARGV0, user])
}

#[cfg(debug_assertions)]
pub(crate) fn restricts_admin(command: &Command) -> bool {
    matches!(command, Command::Argv(argv) if argv.get(2).map(String::as_str) == Some(RESTRICT_SCRIPT))
}

impl Computers {
    /// Turns off set-user-ID programs in running computer `runtime`, at boot `state.boot`, when
    /// `settings` restrict it, and refuses an image user that is root. Runs at each boot before
    /// Caudra starts any program as the computer's user.
    pub(super) async fn enforce_admin(
        &self,
        runtime: &str,
        state: &Lifecycle,
        settings: &ComputerSettings,
    ) -> Result<(), RegistryError> {
        if !settings.admin.restricts(state.kind) {
            return Ok(());
        }
        settings.admin.check(&settings.capabilities)?;
        let user = settings.capabilities.user.as_deref().unwrap_or(ROOT_USER);
        self.run_boot_step(runtime, &restrict_spec(user), RESTRICT_FAILED)
            .await?;
        self.restricted_boots().insert((state.computer, state.boot));
        Ok(())
    }

    /// Enforces a restriction on running computer `runtime` that no boot step of this process
    /// recorded, as a boot another process left unfinished, before anything runs as its user.
    /// Stops the computer when that fails.
    pub(super) async fn ensure_admin(
        &self,
        runtime: &str,
        state: &Lifecycle,
        settings: &ComputerSettings,
    ) -> Result<(), RegistryError> {
        if !settings.admin.restricts(state.kind)
            || self
                .restricted_boots()
                .contains(&(state.computer, state.boot))
        {
            return Ok(());
        }
        let enforced = self.enforce_admin(runtime, state, settings).await;
        if enforced.is_err()
            && let Err(error) = self.backend.stop(runtime).await
        {
            tracing::warn!(computer = %runtime, %error, "a computer whose administrator access could not be restricted kept running");
        }
        enforced
    }

    fn restricted_boots(&self) -> MutexGuard<'_, HashSet<(ComputerId, u64)>> {
        self.restricted_boots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets who may become root in computer `name`. An independent computer changes only while
    /// stopped, since its next boot applies the change. A template draft's setting passes to the
    /// versions sealed from it next.
    pub async fn set_admin(
        &self,
        name: &str,
        expected: &ComputerId,
        admin: AdminAccess,
    ) -> Result<Computer, RegistryError> {
        self.not_creating(name)?;
        let _lifecycle = self.lifecycle.lock().await;
        let (record, _lease) = self.lease(name, Some(expected)).await?;
        let state = self.ready(&record).await?;
        let mut settings = decode(&record)?;
        admin.check(&settings.capabilities)?;
        match state.kind {
            ComputerKind::Draft => {}
            ComputerKind::Independent => {
                if self
                    .backend
                    .info(&runtime(&record, &state))
                    .await?
                    .state
                    .is_up()
                {
                    return Err(RegistryError::Invalid(STOP_FIRST.to_owned()));
                }
            }
            ComputerKind::Linked | ComputerKind::Disposable => {
                return Err(RegistryError::Invalid(FROM_VERSION.to_owned()));
            }
        }
        if settings.admin != admin {
            settings.admin = admin;
            self.replace_settings(&record, &settings).await?;
        }
        self.get(name).await
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use caudra_storage::computers::ComputerKind;

    use super::{AdminAccess, ROOT_USER};
    use crate::catalog::ImageCapabilities;

    const IMAGE_USER: &str = "ubuntu";

    #[test_case(AdminAccess::Restricted, ComputerKind::Independent, true; "restricted_independent")]
    #[test_case(AdminAccess::Restricted, ComputerKind::Linked, true; "restricted_linked")]
    #[test_case(AdminAccess::Restricted, ComputerKind::Disposable, true; "restricted_disposable")]
    #[test_case(AdminAccess::Restricted, ComputerKind::Draft, false; "a_draft_never_restricts_itself")]
    #[test_case(AdminAccess::Allowed, ComputerKind::Linked, false; "allowed")]
    fn a_boot_restricts_every_computer_but_a_draft(
        admin: AdminAccess,
        kind: ComputerKind,
        expected: bool,
    ) {
        assert_eq!(admin.restricts(kind), expected);
    }

    #[test_case(None, false; "no_user")]
    #[test_case(Some(ROOT_USER), false; "root")]
    #[test_case(Some(IMAGE_USER), true; "a_regular_user")]
    fn restricting_needs_a_regular_user(user: Option<&str>, accepted: bool) {
        let capabilities = ImageCapabilities {
            user: user.map(str::to_owned),
            ..ImageCapabilities::default()
        };
        assert_eq!(
            AdminAccess::Restricted.check(&capabilities).is_ok(),
            accepted
        );
        assert!(AdminAccess::Allowed.check(&capabilities).is_ok());
    }
}
