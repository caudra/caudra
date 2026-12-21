use std::time::Duration;

use bytes::Bytes;
use tokio::time::timeout;

use super::{MicrosandboxBackend, MicrosandboxRun};
use crate::backend::{BackendError, ComputerBackend, ExecEvent, ExecRun, FileRead};

const HELPER: &str = include_str!("../../../computer-images/initial-home.py");
const PYTHON: &str = "/usr/bin/python3";
const MAX_REPLY: usize = 1024 * 1024;
const RUN_LIMIT: Duration = Duration::from_secs(30);
const RPC_LIMIT: Duration = Duration::from_secs(40);
const FAILED: &str = "Could not inspect the initial home. Check that Python 3 is installed and the computer is running.";
const CLEANUP_FAILED: &str =
    "Could not remove the temporary reply. Restart the computer to clear its shared memory.";

fn failed() -> BackendError {
    BackendError::Runtime(FAILED.to_owned())
}

impl MicrosandboxBackend {
    pub(super) async fn run_home_helper(
        &self,
        name: &str,
        user: &str,
        request: Vec<u8>,
    ) -> Result<Bytes, BackendError> {
        let sandbox = self.running(name).await?;
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| failed())?;
        let nonce = u128::from_le_bytes(bytes);
        let path = format!("/dev/shm/caudra-home-{nonce:032x}");
        let run = async {
            let handle = sandbox
                .exec_stream_with(PYTHON, |options| {
                    options
                        .args(["-I", "-S", "-B", "-c", HELPER, &path, user])
                        .user("root")
                        .cwd("/")
                        .stdin_bytes(request)
                        .timeout(RUN_LIMIT)
                })
                .await
                .map_err(|_| failed())?;
            let mut run = MicrosandboxRun {
                handle,
                exited: false,
            };
            if !matches!(run.next().await, Ok(Some(ExecEvent::Exited(0)))) {
                let _ = run.kill().await;
                return Err(failed());
            }
            let reply = self
                .read_file(
                    name,
                    &path,
                    FileRead {
                        offset: 0,
                        length: MAX_REPLY,
                        max_size: Some(MAX_REPLY as u64),
                    },
                    None,
                )
                .await
                .map_err(|_| failed())?;
            if reply.size != reply.bytes.len() as u64 {
                return Err(failed());
            }
            Ok(reply.bytes)
        };
        let answer = timeout(RPC_LIMIT, run)
            .await
            .unwrap_or_else(|_| Err(failed()));
        let removed = timeout(RUN_LIMIT, sandbox.fs().remove(&path)).await;
        if answer.is_ok() && !matches!(removed, Ok(Ok(()))) {
            return Err(BackendError::Runtime(CLEANUP_FAILED.to_owned()));
        }
        answer
    }
}
