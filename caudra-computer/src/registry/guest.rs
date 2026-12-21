use std::path::PathBuf;

use caudra_storage::id::ComputerId;
use tokio::time::timeout;

use super::{
    BOOT_SHELL, Boot, Command, Computers, DESKTOP_BOOT_TIMEOUT, DESKTOP_LAUNCH_WAIT, ExecSpec,
    GUEST_ROOT, Launch, NewPassword, ProcessSpec, ROOT_USER, RegistryError, VNC_PASSWORD_FILE_ENV,
    launch, secret,
};

const CONTROL_PASSWORD: &str = "/dev/shm/caudra/password";
const SETUP_FAILED: &str = "could not prepare a private home and temporary system files. Check the template's user with ID 1000, its mounts and free space";
const SETUP: &str = include_str!("../../../computer-images/prepare-home.sh");
const SETUP_ARGV0: &str = "caudra-home";
const SCRIPT_FLAGS: &str = "-ec";

/// Runs shell script `script` as root from the guest's root, `args` its `$0` and arguments.
pub(super) fn root_script(script: &str, args: &[&str]) -> ExecSpec {
    ExecSpec {
        command: Command::Argv(
            [BOOT_SHELL, SCRIPT_FLAGS, script]
                .iter()
                .chain(args)
                .map(|arg| (*arg).to_owned())
                .collect(),
        ),
        process: ProcessSpec {
            cwd: Some(GUEST_ROOT.to_owned()),
            user: Some(ROOT_USER.to_owned()),
            env: Vec::new(),
        },
        timeout: Some(DESKTOP_BOOT_TIMEOUT),
    }
}

impl Computers {
    pub(super) async fn prepare_home(
        &self,
        runtime: &str,
        new: bool,
        draft: bool,
        user: &str,
    ) -> Result<(), RegistryError> {
        let mode = if new { "new" } else { "existing" };
        let role = if draft { "draft" } else { "computer" };
        let spec = root_script(SETUP, &[SETUP_ARGV0, mode, role, user]);
        self.run_boot_step(runtime, &spec, SETUP_FAILED).await
    }

    /// Runs `spec` in running computer `runtime` while it boots, failing with `failure` unless it
    /// exits 0 in time without writing too much.
    pub(super) async fn run_boot_step(
        &self,
        runtime: &str,
        spec: &ExecSpec,
        failure: &str,
    ) -> Result<(), RegistryError> {
        let failed = || RegistryError::Invalid(failure.to_owned());
        let mut run = timeout(DESKTOP_LAUNCH_WAIT, self.backend.exec(runtime, spec))
            .await
            .map_err(|_| failed())??;
        match launch(run.as_mut()).await {
            Launch {
                code: Some(0),
                cut: None,
                ..
            } => Ok(()),
            _ => Err(failed()),
        }
    }

    pub(super) fn boot_secret(
        &self,
        computer: ComputerId,
        generation: u64,
    ) -> Result<PathBuf, RegistryError> {
        Ok(secret::password_path(&self.secrets_dir()?, computer)?
            .with_extension(generation.to_string()))
    }

    pub(super) async fn prepare_password(
        &self,
        computer: ComputerId,
        generation: u64,
        runtime: &str,
    ) -> Result<NewPassword, RegistryError> {
        let file = secret::create_at(self.boot_secret(computer, generation)?)?;
        let guard = NewPassword(Some(file.clone()));
        let password =
            secret::read(&file).map_err(|error| RegistryError::Invalid(error.to_string()))?;
        self.backend
            .write_file(runtime, CONTROL_PASSWORD, password.as_bytes(), None)
            .await?;
        Ok(guard)
    }
}

impl Boot {
    pub(super) fn volatile_password(&mut self) {
        self.command.splice(
            0..0,
            [
                "env".to_owned(),
                format!("{VNC_PASSWORD_FILE_ENV}={CONTROL_PASSWORD}"),
            ],
        );
    }
}
