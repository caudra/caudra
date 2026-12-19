use std::path::PathBuf;

use caudra_storage::id::ComputerId;
use tokio::time::timeout;

use super::{
    BOOT_SHELL, Boot, Command, Computers, DESKTOP_BOOT_TIMEOUT, DESKTOP_LAUNCH_WAIT, ExecSpec,
    GUEST_ROOT, Launch, NewPassword, ProcessSpec, ROOT_USER, RegistryError, VNC_PASSWORD_FILE_ENV,
    launch, secret,
};

const CONTROL_PASSWORD: &str = "/dev/shm/caudra/password";
const SETUP_FAILED: &str = "could not prepare a private home and temporary system files. Check the template's Ubuntu user, mounts and free space";
const SETUP: &str = include_str!("../../../computer-images/prepare-home.sh");

impl Computers {
    pub(super) async fn prepare_home(
        &self,
        runtime: &str,
        new: bool,
        draft: bool,
    ) -> Result<(), RegistryError> {
        let mode = if new { "new" } else { "existing" };
        let role = if draft { "draft" } else { "computer" };
        let spec = ExecSpec {
            command: Command::Argv(
                [BOOT_SHELL, "-ec", SETUP, "caudra-home", mode, role]
                    .map(str::to_owned)
                    .into(),
            ),
            process: ProcessSpec {
                cwd: Some(GUEST_ROOT.to_owned()),
                user: Some(ROOT_USER.to_owned()),
                env: Vec::new(),
            },
            timeout: Some(DESKTOP_BOOT_TIMEOUT),
        };
        let mut run = timeout(DESKTOP_LAUNCH_WAIT, self.backend.exec(runtime, &spec))
            .await
            .map_err(|_| RegistryError::Invalid(SETUP_FAILED.to_owned()))??;
        match launch(run.as_mut()).await {
            Launch {
                code: Some(0),
                cut: None,
                ..
            } => Ok(()),
            _ => Err(RegistryError::Invalid(SETUP_FAILED.to_owned())),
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
            .write_file(runtime, CONTROL_PASSWORD, password.as_bytes())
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
