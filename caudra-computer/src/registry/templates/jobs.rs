use std::time::Duration;

use caudra_storage::auth::now_millis;
use caudra_storage::computers::{ComputerStoreError, Lifecycle};
use caudra_storage::id::ComputerId;
use caudra_storage::spaces::GENERAL;
use tokio::time::timeout;

use super::super::OperationLock;
use super::disposable::DisposableRequest;
use super::{Computer, Computers, EXPIRED, RegistryError};
use crate::backend::{Command, ExecEvent, ExecRun, ExecSpec, ProcessSpec};

const KILL_WAIT: Duration = Duration::from_secs(3);
const LOST_EXIT: &str = "the foreground command ended without an exit status";
const JOB_LOCK: &str = "disposable task";

pub struct ForegroundJob {
    computer: Computer,
    run: Box<dyn ExecRun>,
    _supervisor: Option<OperationLock>,
}

impl Computers {
    pub async fn run_once(
        &self,
        request: DisposableRequest,
        owner: &str,
        command: Command,
    ) -> Result<ForegroundJob, RegistryError> {
        command.program_and_args()?;
        let job = ComputerId::generate();
        let supervisor = self.operation_lock(job, JOB_LOCK).await?;
        let computer = self
            .launch_disposable(request, owner, GENERAL, Some(job.to_string()), None)
            .await?;
        let spec = ExecSpec {
            command,
            process: ProcessSpec::default(),
            timeout: Some(remaining(&computer)),
        };
        let record = &computer.record;
        match self
            .exec_at(
                &record.name,
                spec,
                Some(&record.id),
                Some(computer.lifecycle.boot),
            )
            .await
        {
            Ok(run) => Ok(ForegroundJob {
                computer,
                run,
                _supervisor: supervisor,
            }),
            Err(error) => {
                self.discard_job(&computer).await?;
                Err(error)
            }
        }
    }

    async fn discard_job(&self, computer: &Computer) -> Result<(), RegistryError> {
        let record = &computer.record;
        match self
            .remove_at(
                &record.name,
                true,
                Some(&record.id),
                Some(computer.lifecycle.boot),
            )
            .await
        {
            Ok(_)
            | Err(
                RegistryError::Store(ComputerStoreError::Unknown(_)) | RegistryError::Replaced(_),
            ) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn abandoned_job(&self, state: &Lifecycle) -> Result<bool, RegistryError> {
        let Some(job) = &state.launch.job else {
            return Ok(false);
        };
        let id = job
            .parse::<ComputerId>()
            .map_err(|error| RegistryError::Invalid(error.to_string()))?;
        match self.operation_lock(id, JOB_LOCK).await {
            Ok(guard) => Ok(guard.is_some()),
            Err(RegistryError::Busy(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

fn remaining(computer: &Computer) -> Duration {
    let deadline = computer.lifecycle.launch.deadline_ms.unwrap_or_default();
    Duration::from_millis(deadline.saturating_sub(now_millis()))
}

impl ForegroundJob {
    pub fn computer(&self) -> &Computer {
        &self.computer
    }

    pub async fn wait(
        mut self,
        computers: &Computers,
        mut output: impl FnMut(ExecEvent) -> Result<(), RegistryError>,
        cancelled: impl Future<Output = ()>,
    ) -> Result<i32, RegistryError> {
        let deadline = remaining(&self.computer);
        let execute = async {
            while let Some(event) = self.run.next().await? {
                match event {
                    ExecEvent::Exited(code) => return Ok(code),
                    event => output(event)?,
                }
            }
            Err(RegistryError::Invalid(LOST_EXIT.to_owned()))
        };
        let result = tokio::select! {
            result = timeout(deadline, execute) => result.unwrap_or_else(|_| Err(RegistryError::Invalid(EXPIRED.to_owned()))),
            () = cancelled => Err(RegistryError::Cancelled(self.computer.record.name.clone())),
        };
        if result.is_err() {
            let _ = timeout(KILL_WAIT, self.run.kill()).await;
        }
        computers.discard_job(&self.computer).await?;
        result
    }
}
