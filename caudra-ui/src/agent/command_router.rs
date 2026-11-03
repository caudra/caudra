use std::sync::Arc;

use caudra_agent::agent::cache_warming::{WarmStop, WarmerRef};
use caudra_agent::session::RunCancels;
use caudra_agent::session::control::CancelTarget;
use caudra_agent::{CancelMap, Nudge};

use super::AgentCommand;

pub(super) fn spawn_command_router(
    cmd_rx: flume::Receiver<AgentCommand>,
    cancels: Arc<RunCancels>,
    subagent_cancels: Arc<CancelMap<String>>,
    retry_now: Nudge,
    cache_warmer: WarmerRef,
) {
    smol::spawn(async move {
        while let Ok(cmd) = cmd_rx.recv_async().await {
            match cmd {
                AgentCommand::Cancel { run_id } => {
                    cancels.cancel(CancelTarget::Run(run_id));
                }
                AgentCommand::CancelAll => {
                    cancels.cancel_all();
                    subagent_cancels.cancel_all();
                }
                AgentCommand::CancelSubagent { tool_use_id } => {
                    subagent_cancels.cancel_or_precancel(tool_use_id);
                }
                AgentCommand::RetryNow => retry_now.notify(),
                AgentCommand::PrefixChanged => cache_warmer.stop(WarmStop::PrefixChanged),
                AgentCommand::CacheWarming(mode) => cache_warmer.set_mode(mode),
            }
        }
    })
    .detach();
}
