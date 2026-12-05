use std::path::Path;
use std::sync::Arc;

use caudra_agent::code::js::JsRunner;
use caudra_agent::code::runner as script_runner;
use caudra_agent::session::changes::{ChangeServiceFactory, ChangeStores};
use caudra_agent::tools::{RegistryError, ToolRegistry};
use caudra_config::{FeatureFlags, load_env_files};
use caudra_storage::StateDir;
use caudra_workcell::{HostError, WorkcellHost};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkcellRuntimeError {
    #[error("failed to initialize embedded Workcell tools")]
    Embedded(#[source] HostError),
    #[error("failed to register runtime tools")]
    Registry(#[source] RegistryError),
}

/// The embedded Workcell host whose tools a run registers.
pub struct WorkcellRuntime {
    host: WorkcellHost,
}

impl WorkcellRuntime {
    /// Loads the project's env files, then registers the host's tools.
    pub fn initialize(
        client_cwd: &Path,
        registry: &ToolRegistry,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        load_env_files(client_cwd);
        Self::initialize_session(client_cwd, registry, features)
    }

    pub(super) fn initialize_session(
        client_cwd: &Path,
        registry: &ToolRegistry,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        let host = WorkcellHost::new(client_cwd).map_err(WorkcellRuntimeError::Embedded)?;
        host.register(registry)
            .map_err(WorkcellRuntimeError::Registry)?;
        caudra_agent::tools::native::register_in(registry, features, client_cwd)
            .map_err(WorkcellRuntimeError::Registry)?;
        install_code_runner();
        for warning in host.warnings() {
            eprintln!("warning: {warning}");
        }
        // Every shell call parses its command locally, for the permission check and the ETA, so
        // the WebAssembly parser loads now rather than on the first call.
        workcell_syntax_runtime::warm();
        tracing::debug!(cwd = %client_cwd.display(), "Workcell runtime ready");
        Ok(Self { host })
    }

    /// What sessions on this runtime record their file changes in, sharing
    /// the holders `stores` claimed.
    pub fn change_stores(
        self: &Arc<Self>,
        storage: &StateDir,
        stores: &ChangeStores,
    ) -> ChangeStores {
        let runtime = Arc::clone(self);
        let state = storage.clone();
        let factory: ChangeServiceFactory =
            Arc::new(move |cwd: &Path| Some(runtime.host.change_service(cwd, &state)));
        stores.bound(Some(factory))
    }

    pub fn host(&self) -> &WorkcellHost {
        &self.host
    }
}

/// Makes the JavaScript runtime the `code` tool's runner and starts compiling it, so the first
/// snippet waits less without holding up registration.
fn install_code_runner() {
    script_runner::install(Arc::new(JsRunner::default()));
    JsRunner::warm();
}

#[cfg(test)]
mod tests {
    use caudra_agent::tools::{ToolRegistry, ToolSource};
    use caudra_config::FeatureFlags;

    use super::WorkcellRuntime;

    const EMBEDDED_SOURCE: &str = "the Workcell runtime must register embedded canonical tools";

    #[test]
    fn registers_the_embedded_canonical_tools() {
        let root = tempfile::tempdir().expect("tempdir");
        let registry = ToolRegistry::new();
        WorkcellRuntime::initialize_session(root.path(), &registry, FeatureFlags::all())
            .expect("embedded runtime");

        for name in caudra_workcell::NATIVE_TOOL_NAMES {
            let registered = registry
                .get(name)
                .unwrap_or_else(|| panic!("{EMBEDDED_SOURCE}: missing {name}"));
            assert!(
                matches!(registered.source, ToolSource::Native { ref owner, trusted: true, .. } if owner.as_ref() == caudra_workcell::OWNER),
                "{EMBEDDED_SOURCE}: {name}"
            );
        }
    }
}
