use std::sync::Arc;

use caudra_acp::{AcpHost, AcpParams, ConnectionPolicy};
use caudra_agent::tools::ToolRegistry;
use caudra_agent::worktree::Backend;
use caudra_config::Config;
use caudra_providers::{Model, Timeouts};
use caudra_serve::{
    HostSessions, LinkStore, LinkedProcess, NodeParts, NodePolicy, Projects, Roots, StatusFeed,
};
use caudra_storage::{StateDir, paths};
use caudra_ui::{LinkedTabs, TabHandoff};
use color_eyre::Result;

use crate::cmd::acp;
use crate::cmd::serve::{PeerTerminals, SharedHost, told_to};

const NATIVE_ONLY: &str = "This TUI serves only its open tabs";

pub(super) fn start(
    config: &Config,
    model: &Model,
    storage: &StateDir,
) -> Result<(LinkedProcess, LinkedTabs)> {
    let store = LinkStore::open(storage.persistent_path())?;
    let cwd = std::env::current_dir()?.canonicalize()?;
    let configured = Roots::new(&config.link.roots)?;
    let admitted = configured.paths().is_empty()
        || configured.paths().iter().any(|root| cwd.starts_with(root));
    let roots = Arc::new(Roots::new(&if admitted {
        vec![cwd.clone()]
    } else {
        Vec::new()
    })?);
    let policy = NodePolicy {
        allow_new_sessions: admitted && config.link.allow_new_sessions.unwrap_or(false),
        roots,
        max_permission_mode: config.link.max_permission_mode.clone(),
        services: config.link.services.clone(),
    };
    let params = AcpParams {
        model: model.clone(),
        timeouts: Timeouts {
            connect: config.provider.connect_timeout,
            stream: config.provider.stream_timeout,
        },
        thinking: config
            .always_thinking
            .clone()
            .map(Into::into)
            .unwrap_or_default(),
        system_prompt_profile_override: None,
        permission_mode: None,
        model_policy: Arc::new(config.provider.model_policy.clone()),
        runtime_resolver: Arc::new(|_, _| Err(NATIVE_ONLY.to_owned())),
        accounts: acp::accounts(Some(&model.spec()), &config.provider, storage),
        stored_tools: Arc::clone(ToolRegistry::global_arc()),
        follow: None,
    };
    let handoff = TabHandoff::default();
    let status = StatusFeed::new(Arc::new(PeerTerminals));
    let host = AcpHost::adopting(
        params,
        storage.clone(),
        Some(told_to(&status)),
        Some(handoff.new_session()),
    );
    let tabs = handoff.attach(host.adopter());
    let host = Arc::new(SharedHost::for_hubs(
        host,
        ConnectionPolicy {
            allow_new_sessions: policy.allow_new_sessions,
            roots: policy.roots.paths().to_vec(),
            tui_cwd: Some(cwd),
            max_permission_mode: policy.max_permission_mode.clone(),
        },
    ));
    let projects = Projects::new(
        storage.clone(),
        Backend::select(&config.worktrees, None),
        Arc::clone(&host) as Arc<dyn HostSessions>,
    )
    .browsing(
        config.agent.browser.executable.clone(),
        paths::cache_dir()?,
        config.agent.browser.allow_unsandboxed,
    );
    let process = LinkedProcess::tui(
        store,
        NodeParts {
            state_dir: storage.clone(),
            acp: host,
            projects,
            status,
            policy,
            hubs: config.link.hubs.clone(),
            auto_local: config.link.auto_local,
            label: None,
        },
    )?;
    Ok((process, tabs))
}
