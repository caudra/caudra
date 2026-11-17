use std::env;
use std::path::Path;

use caudra_agent::code::js::JsRunner;
use caudra_agent::code::runner as script_runner;
use caudra_agent::mcp::config::{http_endpoints, load_global_config};
use caudra_agent::session::changes::{ChangeServiceFactory, ChangeStores};
use caudra_agent::tools::{RegistryError, ToolRegistry};
use caudra_agent::workspace_transfer::RemoteRootIdentity;
use caudra_config::sandbox::{Revision, SandboxName, SandboxProfile, persistence::SandboxStore};
use caudra_config::{
    Feature, FeatureDisabled, FeatureFlags, load_env_files, load_global_env_file,
    workcell::{
        RemoteWorkcellSelection, WorkcellProfileError, WorkcellProfiles, WorkcellSelection,
        WorkcellSelectionError, WorkcellSourceRef, load_workcell_profiles, select_workcell,
    },
};
use caudra_sandbox::{Controller as SandboxController, InstanceRecord, ResumePolicy, RuntimeLease};
use caudra_storage::auth::WorkcellCredentialRef;
use caudra_storage::auth::{
    WorkcellCredential, WorkcellCredentialName, WorkcellCredentialNameError,
    load_workcell_credential,
};
use caudra_storage::id::BindingId;
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::remote_operation_journal::{
    RemoteOperationJournal, RemoteOperationJournalError,
};
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_storage::{StateDir, StorageError};
use caudra_workcell::host_contract::ShellEnvironmentSelection;
use caudra_workcell::{
    GuestShellEnvironment, HostError, NamedBearerCredential, RemoteConnectionStatus,
    RemoteHostRegistrationError, RemoteWorkcellClient, RemoteWorkcellError, RemoteWorkcellHost,
    ShellEnvironmentTarget, WorkcellHost,
};
use caudra_workspace::{
    DirectoryNavigation, IdentifierError, SessionBindingId, WorkspaceCapability, WorkspaceError,
    WorkspacePath, WorkspaceReadService, WorkspaceSession,
};
use std::sync::Arc;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::cli::WorkcellSelectorArgs;

const PENDING_REACHABLE_REMEDY: &str = "reconcile it, or inspect its effects and acknowledge it";
const PENDING_UNREACHABLE_REMEDY: &str = "it ran on an earlier workspace generation and cannot be reconciled; inspect its effects and acknowledge it";

enum WorkcellBackend {
    Embedded { _host: WorkcellHost },
    Remote(RemoteWorkcellHost),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkcellOrigin {
    Embedded,
    Loopback,
    SecureRemote,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkcellDisplay {
    pub label: String,
    pub origin: WorkcellOrigin,
    pub cwd: String,
    pub platform: String,
}

#[derive(Debug, Error)]
pub enum WorkcellRuntimeError {
    #[error(transparent)]
    Feature(#[from] FeatureDisabled),
    #[error(transparent)]
    Sandbox(#[from] caudra_sandbox::Error),
    #[error(
        "--sandbox-resume requires a selected sandbox; use --sandbox NAME, or restore a sandbox session with --continue or --session"
    )]
    SandboxSelectionRequired,
    #[error("remote control requires a remote Workcell selection")]
    RemoteRequired,
    #[error("failed to load local Workcell profiles")]
    Profiles(#[source] WorkcellProfileError),
    #[error("failed to select a Workcell backend")]
    Selection(#[source] WorkcellSelectionError),
    #[error("failed to load Workcell credential '{name}'")]
    Credential {
        name: String,
        #[source]
        source: StorageError,
    },
    #[error("Workcell credential '{name}' is not stored")]
    MissingCredential { name: String },
    #[error("the reserved ephemeral Workcell credential name is not usable")]
    EphemeralCredentialName {
        #[source]
        source: WorkcellCredentialNameError,
    },
    #[error("failed to mint a Workcell session binding")]
    SessionBinding(#[source] IdentifierError),
    #[error("failed to connect to the selected remote Workcell")]
    Connection(#[source] RemoteWorkcellError),
    #[error("failed to open the durable remote Workcell operation journal")]
    RemoteJournal(#[source] RemoteOperationJournalError),
    #[error("remote Workcell workspace services are incompatible")]
    Workspace(#[source] WorkspaceError),
    #[error("failed to load remote project context")]
    ProjectContext(#[source] caudra_agent::remote_project_context::RemoteProjectContextError),
    #[error("global MCP configuration is invalid: {0}")]
    GlobalMcp(String),
    #[error("failed to register the selected remote Workcell tools")]
    RemoteRegistration(#[source] RemoteHostRegistrationError),
    #[error("failed to initialize embedded Workcell tools")]
    Embedded(#[source] HostError),
    #[error("failed to register runtime tools")]
    Registry(#[source] RegistryError),
}

pub struct WorkcellRuntime {
    backend: WorkcellBackend,
    workspace_session: Option<WorkspaceSession>,
    stored_binding: Option<StoredWorkspaceBinding>,
    local_documents: Option<Arc<LocalDocumentStore>>,
    remote_project_context: Option<Arc<caudra_agent::remote_project_context::RemoteProjectContext>>,
    display: WorkcellDisplay,
    shell_environment: ShellEnvironmentTarget,
    _sandbox_lifecycle: Option<RuntimeLease>,
}

impl WorkcellRuntime {
    pub fn initialize(
        args: &WorkcellSelectorArgs,
        client_cwd: &Path,
        storage: &StateDir,
        registry: &ToolRegistry,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        Self::initialize_environment(args, client_cwd, storage, registry, true, features)
    }

    pub(super) fn initialize_session(
        args: &WorkcellSelectorArgs,
        client_cwd: &Path,
        storage: &StateDir,
        registry: &ToolRegistry,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        Self::initialize_environment(args, client_cwd, storage, registry, false, features)
    }

    /// A selector whose experiment is off is refused before anything reads
    /// its profiles, credentials, journals, or network.
    fn initialize_environment(
        args: &WorkcellSelectorArgs,
        client_cwd: &Path,
        storage: &StateDir,
        registry: &ToolRegistry,
        load_environment: bool,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        args.require_features(features)?;
        if let Some(name) = &args.sandbox {
            let name = SandboxName::parse(name).map_err(caudra_sandbox::Error::from)?;
            return Self::initialize_sandbox(
                &name,
                args.sandbox_resume,
                client_cwd,
                storage,
                registry,
                features,
            );
        }
        if args.sandbox_resume {
            return Err(WorkcellRuntimeError::SandboxSelectionRequired);
        }
        let selection = resolve_selection(args)?;

        if load_environment {
            match &selection {
                WorkcellSelection::Embedded => load_env_files(client_cwd),
                WorkcellSelection::Remote(_) => load_global_env_file(),
            }
        }

        Self::initialize_selection(selection, client_cwd, storage, registry, features)
    }

    fn initialize_selection(
        selection: WorkcellSelection,
        client_cwd: &Path,
        storage: &StateDir,
        registry: &ToolRegistry,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        match selection {
            WorkcellSelection::Embedded => Self::embedded(client_cwd, registry, features),
            WorkcellSelection::Remote(selection) => {
                let client = connect_remote(&selection, storage, features)?;
                Self::initialize_remote(
                    *selection, client, client_cwd, storage, registry, None, features,
                )
            }
        }
    }

    pub fn initialize_sandbox(
        name: &SandboxName,
        resume: bool,
        client_cwd: &Path,
        storage: &StateDir,
        registry: &ToolRegistry,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        Self::initialize_sandbox_reviewed(
            name, resume, client_cwd, storage, registry, None, features,
        )
    }

    pub fn initialize_sandbox_reviewed(
        name: &SandboxName,
        resume: bool,
        client_cwd: &Path,
        storage: &StateDir,
        registry: &ToolRegistry,
        revision: Option<&Revision>,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        let SandboxConnection {
            selection,
            client,
            binding,
            lease,
            shell_environment: (profile, shell_selection),
        } = connect_sandbox(name, resume, storage, revision, features)?;
        let guest =
            GuestShellEnvironment::attach(client.clone(), name.clone(), profile, shell_selection);
        let mut runtime = Self::initialize_remote(
            selection,
            client,
            client_cwd,
            storage,
            registry,
            Some((binding, lease)),
            features,
        )?;
        runtime.display.label = format!("sandbox '{name}'");
        runtime.shell_environment = ShellEnvironmentTarget::Sandbox(guest);
        Ok(runtime)
    }

    /// Shared by direct and managed connections, so it checks neither
    /// experiment: each entry point checked its own before connecting.
    fn initialize_remote(
        selection: RemoteWorkcellSelection,
        client: RemoteWorkcellClient,
        client_cwd: &Path,
        storage: &StateDir,
        registry: &ToolRegistry,
        sandbox: Option<(StoredWorkspaceBinding, RuntimeLease)>,
        features: FeatureFlags,
    ) -> Result<Self, WorkcellRuntimeError> {
        let workspace = client
            .workspace_handle()
            .map_err(WorkcellRuntimeError::Workspace)?;
        let session_binding = client.session_binding().clone();
        let root_cursor = client.root_cursor().clone();
        let (stored_binding, sandbox_lifecycle) = match sandbox {
            Some((binding, lease)) => (binding, Some(lease)),
            None => (client.stored_binding().clone(), None),
        };
        let workspace_session = WorkspaceSession::new(workspace, session_binding, root_cursor)
            .map_err(WorkcellRuntimeError::Workspace)?;
        // A sandbox runs the Workcell its image ships, so one without change
        // records is out of date. Any other host may lack them: its calls run
        // unrecorded and file revert is unavailable.
        if sandbox_lifecycle.is_some() {
            workspace_session
                .workspace()
                .capabilities()
                .require(WorkspaceCapability::ChangeRecords)
                .map_err(WorkcellRuntimeError::Workspace)?;
        }
        let local_documents = Arc::new(LocalDocumentStore::remote(
            storage.clone(),
            workspace_session.binding(),
        ));
        let remote_project_context = smol::block_on(
            caudra_agent::remote_project_context::load_remote_project_context(
                &workspace_session,
                features,
            ),
        )
        .map_err(WorkcellRuntimeError::ProjectContext)?;
        // A host that will not make a scratch directory costs the model a path,
        // never the session, so the outcome is adopted rather than propagated.
        let _ = smol::block_on(caudra_agent::scratch::prepare_remote(&workspace_session));
        for pending in client.pending_remote_operations() {
            let remedy = if pending.reachable {
                PENDING_REACHABLE_REMEDY
            } else {
                PENDING_UNREACHABLE_REMEDY
            };
            eprintln!(
                "warning: remote operation {} ({}) has no confirmed outcome; {remedy}",
                pending.operation_id.as_str(),
                pending.operation_kind
            );
        }
        let label = match &selection.source {
            WorkcellSourceRef::Direct => "direct remote Workcell".to_owned(),
            WorkcellSourceRef::Profile(profile) => {
                format!("Workcell profile '{profile}'")
            }
        };
        let display = WorkcellDisplay {
            label,
            origin: if selection.endpoint.is_loopback() {
                WorkcellOrigin::Loopback
            } else {
                WorkcellOrigin::SecureRemote
            },
            cwd: client.descriptor().cwd.display_path.as_str().to_owned(),
            platform: format!(
                "remote Workcell ({})",
                client.descriptor().path_style.as_str()
            ),
        };
        let shell_environment = ShellEnvironmentTarget::Remote {
            label: display.label.clone(),
        };
        let host = RemoteWorkcellHost::new(client);
        let (global_mcp, errors) = load_global_config(client_cwd);
        if !errors.is_empty() {
            return Err(WorkcellRuntimeError::GlobalMcp(errors.to_string()));
        }
        host.register_with_generic_mcp_endpoints(registry, http_endpoints(&global_mcp))
            .map_err(WorkcellRuntimeError::RemoteRegistration)?;
        caudra_agent::tools::native::register_remote(
            registry,
            remote_project_context.skills(),
            features,
        )
        .map_err(WorkcellRuntimeError::Registry)?;
        install_code_runner();
        Ok(Self {
            backend: WorkcellBackend::Remote(host),
            workspace_session: Some(workspace_session),
            stored_binding: Some(stored_binding),
            local_documents: Some(local_documents),
            remote_project_context: Some(remote_project_context),
            display,
            shell_environment,
            _sandbox_lifecycle: sandbox_lifecycle,
        }
        .ready())
    }

    fn embedded(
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
        Ok(Self {
            backend: WorkcellBackend::Embedded { _host: host },
            workspace_session: None,
            stored_binding: None,
            local_documents: None,
            remote_project_context: None,
            _sandbox_lifecycle: None,
            shell_environment: ShellEnvironmentTarget::Local,
            display: WorkcellDisplay {
                label: "embedded Workcell".to_owned(),
                origin: WorkcellOrigin::Embedded,
                cwd: client_cwd.to_string_lossy().into_owned(),
                platform: std::env::consts::OS.to_owned(),
            },
        }
        .ready())
    }

    fn ready(self) -> Self {
        tracing::debug!(
            remote = self.is_remote(),
            source = %self.display().label,
            origin = ?self.display().origin,
            workspace_session = self.workspace_session().is_some(),
            local_documents = self.local_documents().is_some(),
            connection = ?self.connection_status(),
            "Workcell runtime ready"
        );
        self
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.backend, WorkcellBackend::Remote(_))
    }

    /// What sessions on this runtime record their file changes in, sharing
    /// the holders `stores` claimed. A remote runtime keeps no local store.
    pub fn change_stores(
        self: &Arc<Self>,
        storage: &StateDir,
        stores: &ChangeStores,
    ) -> ChangeStores {
        stores.bound(self.local_host().is_some().then(|| {
            let runtime = Arc::clone(self);
            let state = storage.clone();
            let factory: ChangeServiceFactory = Arc::new(move |cwd: &Path| {
                runtime
                    .local_host()
                    .map(|host| host.change_service(cwd, &state))
            });
            factory
        }))
    }

    pub fn local_host(&self) -> Option<&WorkcellHost> {
        match &self.backend {
            WorkcellBackend::Embedded { _host } => Some(_host),
            WorkcellBackend::Remote(_) => None,
        }
    }

    pub fn stored_binding(&self) -> Option<&StoredWorkspaceBinding> {
        self.stored_binding.as_ref()
    }

    pub fn workspace_session(&self) -> Option<&WorkspaceSession> {
        self.workspace_session.as_ref()
    }

    pub fn local_documents(&self) -> Option<&Arc<LocalDocumentStore>> {
        self.local_documents.as_ref()
    }

    pub fn remote_project_context(
        &self,
    ) -> Option<&Arc<caudra_agent::remote_project_context::RemoteProjectContext>> {
        self.remote_project_context.as_ref()
    }

    pub fn display(&self) -> &WorkcellDisplay {
        &self.display
    }

    pub fn shell_environment(&self) -> &ShellEnvironmentTarget {
        &self.shell_environment
    }

    pub fn connection_status(&self) -> Option<RemoteConnectionStatus> {
        match &self.backend {
            WorkcellBackend::Embedded { .. } => None,
            WorkcellBackend::Remote(host) => Some(host.client().connection_status()),
        }
    }
}

/// Reads `workcell.toml` only for a named profile, so a broken profile file
/// cannot stop a local session or a direct endpoint.
fn resolve_selection(
    args: &WorkcellSelectorArgs,
) -> Result<WorkcellSelection, WorkcellRuntimeError> {
    if !args.is_direct() {
        return Ok(WorkcellSelection::Embedded);
    }
    let profiles = match args.profile {
        Some(_) => load_workcell_profiles().map_err(WorkcellRuntimeError::Profiles)?,
        None => WorkcellProfiles::default(),
    };
    select_workcell(
        &profiles,
        args.profile.as_deref(),
        args.endpoint.as_deref(),
        args.cwd.as_deref(),
        args.credential_ref.as_deref(),
    )
    .map_err(WorkcellRuntimeError::Selection)
}

/// A bearer supplied by the process that launched us, for endpoints whose token
/// is minted per sandbox and dies with it. Saving such a token would leave the
/// auth store full of credentials for machines that no longer exist.
const EPHEMERAL_TOKEN_ENV: &str = "CAUDRA_WORKCELL_TOKEN";
/// Names the ephemeral credential in diagnostics. It is never written to the
/// auth store, so it cannot collide with a saved credential.
const EPHEMERAL_CREDENTIAL_NAME: &str = "ephemeral";

/// The saved reference wins when both are present: an explicit selector should
/// never be silently overridden by an inherited environment variable.
fn resolve_credential(
    selection: &RemoteWorkcellSelection,
    storage: &StateDir,
) -> Result<Option<NamedBearerCredential>, WorkcellRuntimeError> {
    if let Some(reference) = selection.credential_ref.as_ref() {
        let name = reference.name();
        let credential = load_workcell_credential(storage, name)
            .map_err(|source| WorkcellRuntimeError::Credential {
                name: name.to_string(),
                source,
            })?
            .ok_or_else(|| WorkcellRuntimeError::MissingCredential {
                name: name.to_string(),
            })?;
        return Ok(Some(NamedBearerCredential::new(name.clone(), credential)));
    }

    // Selection already refused a non-loopback endpoint without a saved
    // reference, so an inherited variable can only ever reach a local sandbox.
    env::var(EPHEMERAL_TOKEN_ENV)
        .ok()
        .filter(|token| !token.is_empty())
        .map(ephemeral_credential)
        .transpose()
}

fn ephemeral_credential(token: String) -> Result<NamedBearerCredential, WorkcellRuntimeError> {
    let name = WorkcellCredentialName::new(EPHEMERAL_CREDENTIAL_NAME)
        .map_err(|source| WorkcellRuntimeError::EphemeralCredentialName { source })?;
    let credential =
        WorkcellCredential::new(token).map_err(|source| WorkcellRuntimeError::Credential {
            name: EPHEMERAL_TOKEN_ENV.to_string(),
            source,
        })?;
    Ok(NamedBearerCredential::new(name, credential))
}

/// A direct connection only; a sandbox reaches the shared transport through
/// `connect_sandbox` under its own experiment.
fn connect_remote(
    selection: &RemoteWorkcellSelection,
    storage: &StateDir,
    features: FeatureFlags,
) -> Result<RemoteWorkcellClient, WorkcellRuntimeError> {
    features.require(Feature::RemoteWorkcell)?;
    let credential = resolve_credential(selection, storage)?;
    connect_remote_with_credential(selection, storage, credential)
}

fn connect_remote_with_credential(
    selection: &RemoteWorkcellSelection,
    storage: &StateDir,
    credential: Option<NamedBearerCredential>,
) -> Result<RemoteWorkcellClient, WorkcellRuntimeError> {
    let journal =
        RemoteOperationJournal::open(storage).map_err(WorkcellRuntimeError::RemoteJournal)?;
    let binding_id = SessionBindingId::new(format!("caudra-{}", BindingId::generate()))
        .map_err(WorkcellRuntimeError::SessionBinding)?;
    smol::block_on(RemoteWorkcellClient::connect(
        selection,
        credential,
        binding_id,
        journal,
        CancellationToken::new(),
    ))
    .map_err(WorkcellRuntimeError::Connection)
}

struct SandboxConnection {
    selection: RemoteWorkcellSelection,
    client: RemoteWorkcellClient,
    binding: StoredWorkspaceBinding,
    lease: RuntimeLease,
    shell_environment: (Option<SandboxName>, ShellEnvironmentSelection),
}

fn connect_sandbox(
    name: &SandboxName,
    resume: bool,
    storage: &StateDir,
    revision: Option<&Revision>,
    features: FeatureFlags,
) -> Result<SandboxConnection, WorkcellRuntimeError> {
    features.require(Feature::Sandboxes)?;
    if revision.is_none() {
        load_global_env_file();
    }
    let controller = SandboxController::new(storage)?;
    let mut ticket = if let Some(revision) = revision {
        smol::block_on(controller.prepare_attach_at(name, revision))?
    } else {
        smol::block_on(controller.prepare_attach(
            name,
            if resume {
                ResumePolicy::Confirmed
            } else {
                ResumePolicy::Refuse
            },
        ))?
    };
    let mut selection = ticket.selection.clone();
    let shell_environment = sandbox_shell_environment(&ticket.record);
    let credential = ephemeral_credential(ticket.take_token())?;
    selection.credential_ref = Some(WorkcellCredentialRef::new(credential.name().clone()));
    let client = connect_remote_with_credential(&selection, storage, Some(credential))?;
    let (binding, lease) = controller.confirm_attachment(ticket, client.stored_binding())?;
    Ok(SandboxConnection {
        selection,
        client,
        binding,
        lease,
        shell_environment,
    })
}

/// The saved profile wins, so `/env` edits reach later attaches. The launch snapshot covers a
/// profile deleted since, and an instance with neither forwards what its guest allows.
fn sandbox_shell_environment(
    record: &InstanceRecord,
) -> (Option<SandboxName>, ShellEnvironmentSelection) {
    let Some(launch) = record.launch.as_ref().map(|launch| launch.configuration()) else {
        return (None, ShellEnvironmentSelection::everything());
    };
    let saved = SandboxStore::user_global()
        .and_then(|store| store.load())
        .ok()
        .and_then(|loaded| {
            loaded
                .saved()
                .configuration()
                .profiles
                .get(&launch.profile_name)
                .map(SandboxProfile::effective_shell_env)
        });
    (
        Some(launch.profile_name.clone()),
        saved.unwrap_or_else(|| launch.profile.value().effective_shell_env()),
    )
}

pub struct ControlConnection {
    pub workspace: WorkspaceSession,
    _lifecycle: Option<RuntimeLease>,
}

pub(super) fn connect_transfer(
    name: &SandboxName,
    revision: &Revision,
    root: &WorkspacePath,
    state: &StateDir,
    features: FeatureFlags,
) -> Result<(RemoteWorkcellClient, RemoteRootIdentity, RuntimeLease), WorkcellRuntimeError> {
    let connected = connect_sandbox(name, false, state, Some(revision), features)?;
    let base = &connected.selection.cwd;
    let parents = if base.is_root() {
        0
    } else {
        base.as_str().split('/').count()
    };
    let navigation =
        DirectoryNavigation::new(format!("{}{}", "../".repeat(parents), root.as_str()))
            .map_err(|_| WorkcellRuntimeError::Workspace(WorkspaceError::PermissionDenied))?;
    let resolved = smol::block_on(connected.client.navigate_directory(
        connected.client.session_binding(),
        connected.client.root_cursor(),
        &navigation,
    ))
    .map_err(WorkcellRuntimeError::Workspace)?;
    if resolved.resource.path.as_ref() != Some(root) {
        return Err(WorkcellRuntimeError::Workspace(
            WorkspaceError::IdentityMismatch,
        ));
    }
    let identity = RemoteRootIdentity {
        binding: connected.client.session_binding().clone(),
        cursor: resolved.cursor,
        cwd: root.clone(),
    };
    Ok((connected.client, identity, connected.lease))
}

pub fn connect_control(
    args: &WorkcellSelectorArgs,
    storage: &StateDir,
    features: FeatureFlags,
) -> Result<ControlConnection, WorkcellRuntimeError> {
    args.require_features(features)?;
    let (client, lifecycle) = if let Some(name) = &args.sandbox {
        let name = SandboxName::parse(name).map_err(caudra_sandbox::Error::from)?;
        let connected = connect_sandbox(&name, args.sandbox_resume, storage, None, features)?;
        (connected.client, Some(connected.lease))
    } else {
        let WorkcellSelection::Remote(selection) = resolve_selection(args)? else {
            return Err(WorkcellRuntimeError::RemoteRequired);
        };
        load_global_env_file();
        (connect_remote(&selection, storage, features)?, None)
    };
    let workspace = WorkspaceSession::new(
        client
            .workspace_handle()
            .map_err(WorkcellRuntimeError::Workspace)?,
        client.session_binding().clone(),
        client.root_cursor().clone(),
    )
    .map_err(WorkcellRuntimeError::Workspace)?;
    Ok(ControlConnection {
        workspace,
        _lifecycle: lifecycle,
    })
}

/// Makes the JavaScript runtime the `code` tool's runner and starts compiling it, so the first
/// snippet waits less without holding up registration.
fn install_code_runner() {
    script_runner::install(Arc::new(JsRunner::default()));
    JsRunner::warm();
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use crate::cli::WorkcellSelectorArgs;
    use caudra_agent::tools::{ToolRegistry, ToolSource};
    use caudra_config::workcell::{WorkcellProfiles, select_workcell};
    use caudra_config::{Feature, FeatureDisabled, FeatureFlags};
    use caudra_storage::StateDir;

    use super::{
        EPHEMERAL_CREDENTIAL_NAME, WorkcellOrigin, WorkcellRuntime, WorkcellRuntimeError,
        ephemeral_credential,
    };

    const EMBEDDED_SOURCE: &str = "default Workcell runtime must register embedded canonical tools";
    const CREDENTIAL_NAME: &str = "missing-test-credential";
    const REJECTS_UNUSABLE_TOKEN: &str = "a token the transport cannot send must fail loudly";
    const SECRET_ENDPOINT: &str = "https://workcell.example/private/tenant";
    const INVALID_DISCOVER_RESPONSE: &str = "{}";
    const MAX_TEST_REQUEST_BYTES: usize = 4096;

    #[test_case::test_case(false; "session_initialization")]
    #[test_case::test_case(true; "environment_initialization")]
    fn resume_without_selection_fails_before_initializing_a_backend(load_environment: bool) {
        let root = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(root.path().join("state"));
        let registry = ToolRegistry::new();
        let args = WorkcellSelectorArgs {
            sandbox_resume: true,
            ..Default::default()
        };
        assert!(matches!(
            WorkcellRuntime::initialize_environment(
                &args,
                root.path(),
                &storage,
                &registry,
                load_environment,
                FeatureFlags::all(),
            ),
            Err(WorkcellRuntimeError::SandboxSelectionRequired)
        ));
        for name in caudra_workcell::NATIVE_TOOL_NAMES {
            assert!(registry.get(name).is_none());
        }
        assert!(!storage.path().exists());
    }

    #[test]
    fn missing_sandbox_never_falls_back_or_registers_embedded_tools() {
        let root = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(root.path().join("state"));
        let registry = ToolRegistry::new();
        let args = WorkcellSelectorArgs {
            sandbox: Some("does-not-exist".into()),
            ..Default::default()
        };
        assert!(
            WorkcellRuntime::initialize(
                &args,
                root.path(),
                &storage,
                &registry,
                FeatureFlags::all()
            )
            .is_err()
        );
        for name in caudra_workcell::NATIVE_TOOL_NAMES {
            assert!(registry.get(name).is_none());
        }
        assert!(!storage.path().join("sandboxes/instances.json").exists());
    }

    #[test_case::test_case(Some("box"), None, Feature::Sandboxes; "sandbox")]
    #[test_case::test_case(None, Some(SECRET_ENDPOINT), Feature::RemoteWorkcell; "direct_endpoint")]
    fn disabled_selectors_are_refused_before_any_backend(
        sandbox: Option<&str>,
        endpoint: Option<&str>,
        feature: Feature,
    ) {
        let root = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(root.path().join("state"));
        let registry = ToolRegistry::new();
        let args = WorkcellSelectorArgs {
            sandbox: sandbox.map(Into::into),
            endpoint: endpoint.map(Into::into),
            cwd: endpoint.map(|_| "project".into()),
            ..Default::default()
        };
        let error = WorkcellRuntime::initialize(
            &args,
            root.path(),
            &storage,
            &registry,
            FeatureFlags::all().without(feature),
        )
        .err()
        .expect("a disabled selector must fail");
        assert!(matches!(
            error,
            WorkcellRuntimeError::Feature(FeatureDisabled(disabled)) if disabled == feature
        ));
        assert!(
            registry
                .get(caudra_workcell::NATIVE_TOOL_NAMES[0])
                .is_none()
        );
        assert!(!storage.path().exists());
    }

    #[test]
    fn managed_sandboxes_do_not_need_direct_remote() {
        let root = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(root.path().join("state"));
        let args = WorkcellSelectorArgs {
            sandbox: Some("does-not-exist".into()),
            ..Default::default()
        };
        let error = WorkcellRuntime::initialize(
            &args,
            root.path(),
            &storage,
            &ToolRegistry::new(),
            FeatureFlags::NONE.with(Feature::Sandboxes),
        )
        .err()
        .expect("a missing sandbox must fail");
        assert!(
            !matches!(error, WorkcellRuntimeError::Feature(_)),
            "{error}"
        );
    }

    #[test]
    fn embedded_runtime_registers_workflow_only_when_it_is_on() {
        let root = tempfile::tempdir().unwrap();
        for (features, registered) in [
            (FeatureFlags::NONE, false),
            (FeatureFlags::NONE.with(Feature::Workflows), true),
        ] {
            let registry = ToolRegistry::new();
            WorkcellRuntime::embedded(root.path(), &registry, features).unwrap();
            assert_eq!(
                registry
                    .get(caudra_agent::tools::WORKFLOW_TOOL_NAME)
                    .is_some(),
                registered
            );
        }
    }

    #[test]
    fn ephemeral_credential_uses_the_reserved_name() {
        let credential = ephemeral_credential("sandbox-token".to_owned()).unwrap();

        assert_eq!(credential.name().as_str(), EPHEMERAL_CREDENTIAL_NAME);
    }

    #[test_case::test_case("" ; "empty")]
    #[test_case::test_case("has space" ; "embedded_whitespace")]
    #[test_case::test_case("trailing\n" ; "trailing_newline")]
    fn ephemeral_credential_rejects_an_unusable_token(token: &str) {
        assert!(
            ephemeral_credential(token.to_owned()).is_err(),
            "{REJECTS_UNUSABLE_TOKEN}"
        );
    }

    #[test]
    fn embedded_default_preserves_registration_and_context() {
        let root = tempfile::tempdir().expect("tempdir");
        let registry = ToolRegistry::new();
        let runtime = WorkcellRuntime::embedded(root.path(), &registry, FeatureFlags::all())
            .expect("embedded runtime");

        assert!(!runtime.is_remote());
        assert_eq!(runtime.display().origin, WorkcellOrigin::Embedded);
        assert!(runtime.workspace_session().is_none());
        assert!(runtime.local_documents().is_none());
        assert!(runtime.connection_status().is_none());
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

    #[test]
    fn missing_remote_credential_fails_without_registering_tools_or_leaking_endpoint() {
        let root = tempfile::tempdir().expect("tempdir");
        let storage = StateDir::from_path(root.path().join("state"));
        let registry = ToolRegistry::new();
        let selection = select_workcell(
            &WorkcellProfiles::default(),
            None,
            Some(SECRET_ENDPOINT),
            Some("project"),
            Some(&format!("credential:{CREDENTIAL_NAME}")),
        )
        .expect("valid remote selection");

        let error = WorkcellRuntime::initialize_selection(
            selection,
            root.path(),
            &storage,
            &registry,
            FeatureFlags::all(),
        )
        .err()
        .expect("missing credential must fail");

        assert!(matches!(
            &error,
            WorkcellRuntimeError::MissingCredential { .. }
        ));
        assert!(error.to_string().contains(CREDENTIAL_NAME));
        assert!(!format!("{error:?}").contains(SECRET_ENDPOINT));
        for name in caudra_workcell::NATIVE_TOOL_NAMES {
            assert!(registry.get(name).is_none(), "unexpected tool {name}");
        }
    }

    #[test]
    fn unavailable_remote_journal_fails_before_connecting_or_registering_tools() {
        let root = tempfile::tempdir().expect("tempdir");
        let persistent_file = root.path().join("not-a-state-directory");
        std::fs::write(&persistent_file, "occupied").expect("write persistent blocker");
        let storage = StateDir::split(root.path().join("volatile"), persistent_file);
        let registry = ToolRegistry::new();
        let selection = select_workcell(
            &WorkcellProfiles::default(),
            None,
            Some("http://127.0.0.1:9/mcp"),
            Some("project"),
            None,
        )
        .expect("valid loopback selection");

        let error = WorkcellRuntime::initialize_selection(
            selection,
            root.path(),
            &storage,
            &registry,
            FeatureFlags::all(),
        )
        .err()
        .expect("unavailable journal must fail");

        assert!(matches!(error, WorkcellRuntimeError::RemoteJournal(_)));
        for name in caudra_workcell::NATIVE_TOOL_NAMES {
            assert!(registry.get(name).is_none(), "unexpected tool {name}");
        }
    }

    #[test]
    fn handshake_contract_failure_registers_no_canonical_tools() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut request = [0; MAX_TEST_REQUEST_BYTES];
            let _ = stream.read(&mut request).expect("read request");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{INVALID_DISCOVER_RESPONSE}",
                INVALID_DISCOVER_RESPONSE.len()
            )
            .expect("write response");
        });
        let root = tempfile::tempdir().expect("tempdir");
        let storage = StateDir::from_path(root.path().join("state"));
        let registry = ToolRegistry::new();
        let endpoint = format!("http://{address}");
        let selection = select_workcell(
            &WorkcellProfiles::default(),
            None,
            Some(&endpoint),
            Some("project"),
            None,
        )
        .expect("valid loopback selection");

        let error = WorkcellRuntime::initialize_selection(
            selection,
            root.path(),
            &storage,
            &registry,
            FeatureFlags::all(),
        )
        .err()
        .expect("invalid handshake must fail");
        server.join().expect("test server");

        assert!(matches!(error, WorkcellRuntimeError::Connection(_)));
        for name in caudra_workcell::NATIVE_TOOL_NAMES {
            assert!(registry.get(name).is_none(), "unexpected tool {name}");
        }
    }
}
