use std::io;
use std::path::Path;
use std::sync::Arc;

use caudra_acp::{AcpHost, AcpParams};
use caudra_agent::tools::ToolRegistry;
use caudra_agent::worktree::Backend;
use caudra_config::Config;
use caudra_providers::{Model, Timeouts};
use caudra_serve::{
    HostSessions, LinkStore, LinkedProcess, LiveNodePolicy, NodeParts, NodePolicy, Projects, Roots,
    StatusFeed,
};
use caudra_storage::{StateDir, paths};
use caudra_ui::{LinkedTabs, TabHandoff};
use color_eyre::Result;

use crate::cmd::acp;
use crate::cmd::serve::{PeerTerminals, SharedHost, told_to};

const NATIVE_ONLY: &str = "This TUI serves only its open tabs";
const POLICY_FAILED: &str = "Remote control paused because the new directory could not be shared";

pub(super) fn start(
    config: &Config,
    model: &Model,
    storage: &StateDir,
) -> Result<(LinkedProcess, LinkedTabs)> {
    let store = LinkStore::open(storage.persistent_path())?;
    let cwd = std::env::current_dir()?.canonicalize()?;
    let configured = Roots::new(&config.link.roots)?;
    let (roots, admitted) = roots_for(&configured, &cwd)?;
    let policy = LiveNodePolicy::new(
        NodePolicy {
            allow_new_sessions: admitted && config.link.allow_new_sessions.unwrap_or(false),
            roots,
            max_permission_mode: config.link.max_permission_mode.clone(),
            services: config.link.services.clone(),
        },
        Some(cwd),
    );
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
    let live = policy.clone();
    let allow_new = config.link.allow_new_sessions.unwrap_or(false);
    let tabs = handoff
        .attach(host.adopter())
        .with_directory_policy(move |cwd| {
            update_directory_policy(&live, &configured, cwd, allow_new)
        });
    let host = Arc::new(SharedHost::for_hubs(host, policy.clone()));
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

fn roots_for(configured: &Roots, cwd: &Path) -> io::Result<(Arc<Roots>, bool)> {
    let admitted = configured.paths().is_empty()
        || configured.paths().iter().any(|root| cwd.starts_with(root));
    let paths = if admitted {
        vec![cwd.to_path_buf()]
    } else {
        Vec::new()
    };
    Ok((Arc::new(Roots::new(&paths)?), admitted))
}

fn update_directory_policy(
    live: &LiveNodePolicy,
    configured: &Roots,
    cwd: &Path,
    allow_new: bool,
) -> Result<(), String> {
    let updated = (|| {
        let cwd = cwd.canonicalize()?;
        let (roots, admitted) = roots_for(configured, &cwd)?;
        let current = live.snapshot();
        live.update(
            NodePolicy {
                roots,
                allow_new_sessions: admitted && allow_new,
                ..current.policy.clone()
            },
            Some(cwd),
            current.paused,
        )
    })();
    updated.map_err(|error| {
        if let Err(pausing) = live.set_paused(true) {
            tracing::error!(%pausing, "could not pause linked control after a directory policy failure");
        }
        format!("{POLICY_FAILED}: {error}")
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::slice;
    use std::sync::Arc;

    use caudra_config::LinkService;
    use caudra_serve::{LiveNodePolicy, NodePolicy, Roots};
    use caudra_storage::sessions::PermissionMode;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{POLICY_FAILED, update_directory_policy};

    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const MISSING: &str = "missing";

    #[test_case(true, true; "admitted_creation_enabled")]
    #[test_case(true, false; "admitted_creation_disabled")]
    #[test_case(false, true; "excluded_creation_disabled")]
    fn cd_replaces_the_exact_root_and_creation_policy_without_resuming_control(
        admitted: bool,
        allow_new: bool,
    ) {
        let temp = TempDir::new().unwrap();
        let first = temp.path().join(FIRST);
        let second = temp.path().join(SECOND);
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        let configured =
            Roots::new(&[if admitted { temp.path() } else { &first }.to_owned()]).unwrap();
        let source = LiveNodePolicy::new(
            NodePolicy {
                roots: Arc::new(Roots::new(slice::from_ref(&first)).unwrap()),
                allow_new_sessions: allow_new,
                max_permission_mode: PermissionMode::Ask,
                services: [LinkService::Workbench].into(),
            },
            Some(first),
        );
        source.set_paused(true).unwrap();
        let before = source.snapshot();

        update_directory_policy(&source, &configured, &second, allow_new).unwrap();

        let current = source.snapshot();
        assert_eq!(current.revision.0, before.revision.0 + 1);
        assert_eq!(current.tui_cwd, Some(second.canonicalize().unwrap()));
        assert_eq!(current.policy.allow_new_sessions, admitted && allow_new);
        assert_eq!(
            current.policy.roots.paths().as_ref(),
            if admitted {
                vec![second.canonicalize().unwrap()]
            } else {
                Vec::new()
            }
        );
        assert!(current.paused);
        assert_eq!(current.policy.services, before.policy.services);
        assert_eq!(
            current.policy.max_permission_mode,
            before.policy.max_permission_mode
        );
    }

    #[test]
    fn a_directory_policy_failure_pauses_remote_control() {
        let temp = TempDir::new().unwrap();
        let roots = Arc::new(Roots::new(&[temp.path().to_owned()]).unwrap());
        let source = LiveNodePolicy::from(NodePolicy {
            roots: Arc::clone(&roots),
            allow_new_sessions: true,
            max_permission_mode: PermissionMode::Auto,
            services: LinkService::ALL.into(),
        });

        let error =
            update_directory_policy(&source, &roots, &temp.path().join(MISSING), true).unwrap_err();

        assert!(error.starts_with(POLICY_FAILED));
        assert!(source.snapshot().paused);
    }
}
