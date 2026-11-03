use std::io;
use std::path::Path;
use std::sync::Arc;

use caudra_acp::{AcpHost, AcpParams};
use caudra_agent::tools::ToolRegistry;
use caudra_agent::worktree::Backend;
use caudra_config::{Config, Feature, FeatureDisabled};
use caudra_providers::{Model, Timeouts};
use caudra_serve::{
    HostSessions, LinkPhase, LinkStore, LinkedControl, LinkedProcess, LiveNodePolicy, NodeError,
    NodeParts, NodePolicy, Projects, Roots, StatusFeed,
};
use caudra_storage::{StateDir, paths};
use caudra_ui::{LinkControl, LinkStatus, LinkedTabs, TabHandoff};
use color_eyre::Result;

use crate::cmd::acp;
use crate::cmd::serve::{PeerTerminals, SharedHost, told_to};

const NATIVE_ONLY: &str = "This TUI serves only its open tabs";
const POLICY_FAILED: &str = "Remote control paused because the new directory could not be shared";
const LINKING_UNAVAILABLE: &str = "TUI linking is unavailable";
const NO_LINKS: &str = "No hubs selected. /link <invitation> pairs this machine with a hub.";
const NO_ROOTS: &str = "none";

pub(super) struct LinkState {
    enabled: bool,
    paused: bool,
}

impl Default for LinkState {
    fn default() -> Self {
        Self {
            enabled: true,
            paused: false,
        }
    }
}

impl LinkState {
    pub(super) fn of(process: &LinkedProcess) -> Self {
        let policy = process.policy().snapshot();
        Self {
            enabled: policy.enabled,
            paused: policy.paused,
        }
    }
}

pub(super) fn start(
    config: &Config,
    model: &Model,
    storage: &StateDir,
    hubs: &[String],
    state: &LinkState,
    warnings: &mut Vec<String>,
) -> (Option<LinkedProcess>, Option<LinkedTabs>) {
    if !config.agent.features.enabled(Feature::Serve) {
        if !hubs.is_empty() {
            warnings.push(FeatureDisabled(Feature::Serve).to_string());
        }
        return (None, None);
    }
    match connect(config, model, storage, hubs, state) {
        Ok((process, tabs)) => (Some(process), Some(tabs)),
        Err(error) => {
            warnings.push(format!("{LINKING_UNAVAILABLE}: {error}"));
            (None, None)
        }
    }
}

fn connect(
    config: &Config,
    model: &Model,
    storage: &StateDir,
    hubs: &[String],
    state: &LinkState,
) -> Result<(LinkedProcess, LinkedTabs)> {
    let store = LinkStore::open(storage.persistent_path()).map_err(NodeError::from)?;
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
    policy.set_enabled(state.enabled)?;
    policy.set_paused(state.paused)?;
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
    };
    let handoff = TabHandoff::default();
    let changed = handoff.link_updates();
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
            hubs: if hubs.is_empty() {
                config.link.hubs.clone()
            } else {
                hubs.to_vec()
            },
            auto_local: config.link.auto_local,
            label: None,
        },
    )?;
    let control = process.control();
    let mut watch = control.watch();
    let tabs = tabs.with_controls(Arc::new(Controls(control)), async move {
        while watch.changed().await && changed() {}
    });
    Ok((process, tabs))
}

struct Controls(LinkedControl);

impl LinkControl for Controls {
    fn status(&self) -> LinkStatus {
        let status = self.0.status();
        let policy = self.0.policy();
        let clients: usize = status.hubs.iter().map(|hub| hub.clients).sum();
        let label = if !status.enabled {
            "ADE · off".to_owned()
        } else if status.paused {
            "ADE · paused".to_owned()
        } else if status
            .hubs
            .iter()
            .any(|hub| hub.phase == LinkPhase::Connected)
        {
            format!("ADE · {}", client_count(clients))
        } else {
            "ADE · offline".to_owned()
        };
        let mut lines = vec![label.clone()];
        if status.hubs.is_empty() {
            lines.push(NO_LINKS.into());
        }
        for hub in status.hubs {
            let phase = match hub.phase {
                LinkPhase::Connecting => "connecting".to_owned(),
                LinkPhase::Connected => "connected".to_owned(),
                LinkPhase::Disabled => "off".to_owned(),
                LinkPhase::Revoked => "revoked".to_owned(),
                LinkPhase::Removed => "removed".to_owned(),
                LinkPhase::Failed(error) => error,
            };
            lines.push(format!(
                "{}: {phase}, {}",
                hub.label,
                client_count(hub.clients)
            ));
        }
        let roots = policy
            .policy
            .roots
            .paths()
            .iter()
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let services = policy
            .policy
            .services
            .iter()
            .map(|service| service.name())
            .collect::<Vec<_>>()
            .join(", ");
        let mode = serde_json::to_value(&policy.policy.max_permission_mode)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default();
        lines.push(format!(
            "Roots: {}",
            if roots.is_empty() { NO_ROOTS } else { &roots }
        ));
        lines.push(format!(
            "Services: {}",
            if services.is_empty() {
                NO_ROOTS
            } else {
                &services
            }
        ));
        lines.push(format!(
            "Permission cap: {mode}; new sessions: {}",
            policy.policy.allow_new_sessions
        ));
        LinkStatus {
            label,
            detail: lines.join("\n"),
        }
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.0
            .set_enabled(enabled)
            .map_err(|error| error.to_string())
    }

    fn set_paused(&self, paused: bool) -> Result<(), String> {
        self.0.set_paused(paused).map_err(|error| error.to_string())
    }

    fn list(&self) -> Result<String, String> {
        self.0.list().map_err(|error| error.to_string())
    }

    fn pair(&self, invitation: &str) -> Result<String, String> {
        self.0
            .pair(invitation)
            .map(|label| {
                format!("Paired with {label}. This TUI keeps its selected hubs and policy.")
            })
            .map_err(|error| error.to_string())
    }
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

fn client_count(clients: usize) -> String {
    match clients {
        1 => "1 client".to_owned(),
        count => format!("{count} clients"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::slice;
    use std::sync::Arc;

    use caudra_config::LinkService;
    #[cfg(unix)]
    use caudra_config::{Feature, FeatureFlags, RawConfig};
    #[cfg(unix)]
    use caudra_serve::{LinkStore, NodeError};
    use caudra_serve::{LiveNodePolicy, NodePolicy, Roots};
    #[cfg(unix)]
    use caudra_storage::StateDir;
    use caudra_storage::sessions::PermissionMode;
    use tempfile::TempDir;
    use test_case::test_case;

    #[cfg(unix)]
    use super::{LINKING_UNAVAILABLE, start};
    use super::{POLICY_FAILED, client_count, update_directory_policy};
    #[cfg(unix)]
    use crate::cmd::tui::login_placeholder_model;

    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const MISSING: &str = "missing";
    #[cfg(unix)]
    const GROUP_WRITABLE_MODE: u32 = 0o770;
    #[cfg(unix)]
    const MODE_MASK: u32 = 0o777;

    #[test_case(0, "0 clients"; "none")]
    #[test_case(1, "1 client"; "one")]
    #[test_case(2, "2 clients"; "several")]
    fn client_counts_agree_in_number(clients: usize, expected: &str) {
        assert_eq!(client_count(clients), expected);
    }

    #[cfg(unix)]
    #[test_case(true; "one_warning_when_enabled")]
    #[test_case(false; "no_storage_access_when_disabled")]
    fn a_storage_refusal_leaves_the_tui_running_without_linking(enabled: bool) {
        let temp = TempDir::new().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(GROUP_WRITABLE_MODE)).unwrap();
        let storage = StateDir::from_path(temp.path().to_owned());
        let mut config = RawConfig::default().into_config(false).unwrap();
        config.agent.features = if enabled {
            FeatureFlags::NONE.with(Feature::Serve)
        } else {
            FeatureFlags::NONE
        };
        let refused = NodeError::from(LinkStore::open(storage.persistent_path()).err().unwrap());
        assert!(matches!(refused, NodeError::Storage(_)));
        let mut warnings = Vec::new();

        let (process, tabs) = start(
            &config,
            &login_placeholder_model().unwrap(),
            &storage,
            &[],
            &super::LinkState::default(),
            &mut warnings,
        );

        assert!(process.is_none());
        assert!(tabs.is_none());
        assert_eq!(
            warnings,
            if enabled {
                vec![format!("{LINKING_UNAVAILABLE}: {refused}")]
            } else {
                Vec::new()
            }
        );
        assert_eq!(
            fs::metadata(temp.path()).unwrap().permissions().mode() & MODE_MASK,
            GROUP_WRITABLE_MODE
        );
    }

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
