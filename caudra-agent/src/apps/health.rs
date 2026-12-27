//! What apps' health reads of their dependencies in an agent process: the saved connections, the
//! user's MCP servers with what this process's pool saw of them, and whether the decision engine
//! and the embedding endpoint can answer. The apps page, the trigger preflight and `apps.list` read them through
//! [`Dependencies`], so all three name the same reasons. [`DependencyStamp`] moves when any of
//! them may have changed, without reading them.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use caudra_apps::bindings::Available;
use caudra_apps::health::{
    Assessment, Context, EndpointReadiness, McpObserved, McpServerState, McpServers,
    McpUnusableCause, assess,
};
use caudra_apps::{Apps, Installed, InvokeError};
use caudra_config::decisions::DecisionsConfig;
use caudra_config::global_config_dir;
use caudra_config::mcp::MCP_FILE;
use caudra_config::providers::PROVIDERS_FILE;
use caudra_providers::provider_accounts::hub::{LentMcp, lent_mcp};
use caudra_storage::StateDir;
use caudra_storage::integrations::connections_path;
use tracing::warn;

use super::mcp::{McpPool, Observation, ReadConfig, pool};
use super::{connections, decisions, embeddings, endpoints, settings};
use crate::mcp::config::{McpConfig, McpServerStatus};

/// What apps depend on now, read once for every app assessed with it. Connections that did not
/// read are `None`, which checks none.
pub struct Dependencies {
    pub available: Option<Vec<Available>>,
    pub mcp: McpServers,
    pub decisions: EndpointReadiness,
    pub embeddings: EndpointReadiness,
}

impl Dependencies {
    /// Reads them for `state`. Blocks.
    pub fn read(state: &StateDir) -> Self {
        let available = connections(state)
            .available()
            .inspect_err(|error| warn!(%error, "apps' health did not read the connections"))
            .ok();
        let pool = pool(state);
        let ReadConfig { config, complete } = pool.read();
        Self {
            available,
            mcp: McpServers {
                servers: mcp_states(&config, &pool),
                complete,
            },
            decisions: decisions::readiness(state),
            embeddings: embeddings::readiness(state),
        }
    }

    /// The context an app is assessed in at `now_ms`, a run counting as stalled `stalled_after`
    /// it started.
    pub fn context(&self, now_ms: u64, stalled_after: Duration) -> Context<'_> {
        Context {
            available: self.available.as_deref(),
            mcp: Some(&self.mcp),
            decisions: Some(self.decisions),
            embeddings: Some(self.embeddings),
            now_ms,
            stalled_after,
        }
    }
}

/// How each of `installed` is doing at `now_ms` with `dependencies`, by name. Blocks.
pub fn assessments(
    apps: &Apps,
    installed: &[Installed],
    dependencies: &Dependencies,
    now_ms: u64,
) -> Result<BTreeMap<String, Assessment>, InvokeError> {
    let mut activities = apps.activities(now_ms)?;
    let context = dependencies.context(now_ms, apps.stalled_after());
    Ok(installed
        .iter()
        .map(|app| {
            let activity = activities.remove(&app.meta.name).unwrap_or_default();
            let assessment = assess(&app.meta, &app.revision, &activity, &context);
            (app.meta.name.clone(), assessment)
        })
        .collect())
}

/// Each server `config` defines, with what `pool` saw of it while it runs it as defined now.
pub fn mcp_states(config: &McpConfig, pool: &McpPool) -> Vec<McpServerState> {
    let mut states: Vec<McpServerState> = config
        .mcp
        .iter()
        .filter_map(|(name, raw)| {
            let authority = config.authority(name)?;
            let observed = pool
                .observed(name)
                .filter(|observation| observation.authority == authority)
                .and_then(observed);
            Some(McpServerState {
                name: name.clone(),
                authority,
                enabled: raw.enabled,
                observed,
            })
        })
        .collect();
    states.sort_by(|a, b| a.name.cmp(&b.name));
    states
}

fn observed(observation: Observation) -> Option<McpObserved> {
    let failed = |cause| Some(McpObserved::Failed(cause));
    match observation.status {
        McpServerStatus::Running => Some(McpObserved::Listing(observation.tools)),
        McpServerStatus::NeedsAuth { .. } => failed(McpUnusableCause::SignIn),
        McpServerStatus::Refused => failed(McpUnusableCause::Refused),
        McpServerStatus::Failed(_) => failed(McpUnusableCause::StartFailed),
        McpServerStatus::Disabled
        | McpServerStatus::Connecting
        | McpServerStatus::AwaitingTrust => None,
    }
}

/// When a file was last written and how long it is; `None` while it does not exist.
type Written = Option<(SystemTime, u64)>;

/// What moves when an app's dependencies may have changed: the files they are read from, the
/// servers the hub lends, the global `[decisions]`, and what this process saw of MCP servers and
/// the model endpoints. Reading it reads no file, only their metadata. The active endpoints live
/// in the state database, which it does not watch.
#[derive(Debug, Clone, PartialEq)]
pub struct DependencyStamp {
    files: Vec<Written>,
    lent: LentMcp,
    decisions: DecisionsConfig,
    mcp_generation: u64,
    endpoints_generation: u64,
}

impl DependencyStamp {
    /// Reads it for `state`. Blocks.
    pub fn read(state: &StateDir) -> Self {
        let global = global_config_dir();
        let files = [
            global.as_ref().map(|dir| dir.join(MCP_FILE)),
            global.as_ref().map(|dir| dir.join(PROVIDERS_FILE)),
            Some(connections_path(state)),
        ];
        Self {
            files: files.iter().map(written).collect(),
            lent: lent_mcp(),
            decisions: settings().decisions,
            mcp_generation: pool(state).generation(),
            endpoints_generation: endpoints::generation(),
        }
    }
}

fn written(path: &Option<PathBuf>) -> Written {
    let metadata = fs::metadata(path.as_ref()?).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use caudra_apps::bindings::McpTool;
    use serde_json::json;
    use test_case::test_case;

    use super::{
        McpConfig, McpObserved, McpServerState, McpServerStatus, McpUnusableCause, Observation,
        mcp_states, observed,
    };
    use crate::mcp::config::{McpConfigSource, RawServerConfig, RawStdioFields, RawTransport};

    const SERVER: &str = "linear";
    const COMMAND: &str = "linear-mcp";
    const LIST: &str = "list_issues";
    const TIMEOUT_MS: u64 = 1_000;

    fn config(enabled: bool) -> McpConfig {
        let mut config = McpConfig::default();
        config.mcp.insert(
            SERVER.to_owned(),
            RawServerConfig {
                enabled,
                timeout: TIMEOUT_MS,
                transport: RawTransport::Stdio(RawStdioFields {
                    command: vec![COMMAND.to_owned()],
                    environment: HashMap::new(),
                }),
            },
        );
        config
            .sources
            .insert(SERVER.to_owned(), McpConfigSource::Global);
        config
    }

    #[test_case(true ; "enabled")]
    #[test_case(false ; "disabled")]
    fn a_server_the_pool_does_not_run_is_defined_and_unobserved(enabled: bool) {
        let config = config(enabled);
        let pool = super::super::mcp::stub_pool(SERVER, &[(LIST, true)], json!({}));

        let states = mcp_states(&config, &pool);

        assert_eq!(
            states,
            [McpServerState {
                name: SERVER.to_owned(),
                authority: config.authority(SERVER).unwrap(),
                enabled,
                observed: None,
            }]
        );
    }

    #[test_case(McpServerStatus::Running, Some(McpObserved::Listing(vec![McpTool { name: LIST.to_owned(), read_only: true, refused: None }])) ; "running")]
    #[test_case(McpServerStatus::NeedsAuth { url: None }, Some(McpObserved::Failed(McpUnusableCause::SignIn)) ; "needs_a_sign_in")]
    #[test_case(McpServerStatus::Refused, Some(McpObserved::Failed(McpUnusableCause::Refused)) ; "refused")]
    #[test_case(McpServerStatus::Failed(COMMAND.to_owned()), Some(McpObserved::Failed(McpUnusableCause::StartFailed)) ; "failed")]
    #[test_case(McpServerStatus::Connecting, None ; "connecting")]
    fn what_the_pool_saw_is_what_health_reads(
        status: McpServerStatus,
        expected: Option<McpObserved>,
    ) {
        let observation = Observation {
            authority: String::new(),
            status,
            tools: vec![McpTool {
                name: LIST.to_owned(),
                read_only: true,
                refused: None,
            }],
            calls: 0,
        };

        assert_eq!(observed(observation), expected);
    }
}
