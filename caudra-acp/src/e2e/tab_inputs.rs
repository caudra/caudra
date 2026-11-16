//! What a tab hands the host in place of what the host resolves is what the session opened for
//! it runs with: a sandbox workspace, change stores, how its automations start, automation and
//! autopilot limits, the resolver of its directories, the model it runs on, and the plan it
//! plans in.

use std::fs;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::ErrorCode;
use arc_swap::ArcSwap;
use async_trait::async_trait;
use caudra_agent::automation::catalog::{Frontend, UNAVAILABLE_IN_SDK};
use caudra_agent::headless::{RemoteEnvironment, TabRuntime};
use caudra_agent::prompt::WORKING_DIRECTORY_LABEL;
use caudra_agent::remote_project_context::load_remote_project_context;
use caudra_agent::session::changes::{ChangeServiceFactory, ChangeStores, fetch_index, holder_of};
use caudra_agent::session::turn::ModelSlot;
use caudra_agent::{AgentMode, StoredSession};
use caudra_automation::request::{AutomationRequest, AutomationResponse, ProfileArming};
use caudra_automation::snapshot::{ArmOrigin, AutomationSnapshot, Availability};
use caudra_config::{AutomationsConfig, AutopilotConfig, Feature, FeatureFlags, SnapshotsConfig};
use caudra_providers::model::Model;
use caudra_providers::provider::Provider;
use caudra_storage::id::{SessionId, SessionRef};
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::sessions::{PermissionMode, SessionLease};
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_storage::{StateDir, paths};
use caudra_workcell::WorkcellHost;
use caudra_workspace::{
    AuthenticatedPrincipalId, AuthorityIdentity, ByteContent, CollectionRevision, CwdHandle,
    ListPage, ListRequest, OperationId, ProjectAsset, ProjectAssetContent, ProjectAssetKind,
    ProjectAssetManifest, ProjectAssetTrust, ProjectIdentity, ProjectKey, ReadBytesRequest,
    ReadTextRequest, ResolvedWorkspaceDirectory, ResourceId, ResourceKind, ResourceRevision,
    ResourceScope, ResourceSelector, SessionBindingId, SessionWorkspaceBinding, SourceTrustAnchor,
    TextContent, WorkspaceAssetService, WorkspaceCapabilities, WorkspaceCapability,
    WorkspaceCursor, WorkspaceError, WorkspaceHandle, WorkspacePath, WorkspaceReadService,
    WorkspaceResource, WorkspaceServices, WorkspaceSession,
};
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;

use super::native::{PROJECT, PROMPT, REPLY, open_tab, queue, said, texts_until_reply};
use super::{Host, Models, Reply, isolated, methods, params};
use crate::lifecycle::WORKSPACE_IDENTITY_CHANGED;
use crate::server::{CONNECTION_BUDGET_BYTES, Open, TabAutomations, TabParams, TabWorkspace};
use crate::test_support::{SELECTED_SPEC, TestAccounts};
use crate::{AcpParams, AcpRuntime, AcpRuntimeResolver, locked};

const INSTRUCTIONS_FILE: &str = "AGENTS.md";
const MANIFEST_VERSION: &str = "project-assets.v1";
const MANIFEST_REVISION: &str = "manifest-1";
const ASSET_REVISION: &str = "revision-1";
pub(super) const SANDBOX_CWD: &str = ".";
pub(super) const TAB_SANDBOX: Sandbox = Sandbox {
    subject: "tab",
    rule: "Rule from the tab's sandbox.",
    platform: "tab-sandbox-os",
};
const RESOLVED_SANDBOX: Sandbox = Sandbox {
    subject: "resolved",
    rule: "Rule from the host's sandbox.",
    platform: "host-sandbox-os",
};
const HOST_RULE: &str = "Rule from the checkout Caudra runs in.";
const LOCAL_RULE: &str = "Rule from the directory the tab opened.";
const TAB_TURNS_PER_HOUR: u32 = 7;
const TAB_AUTOPILOT_MINUTES: u32 = 11;
const HOST_REFUSES: &str = "this host opens its tabs' sessions only";
const UNREAD_AUTOMATIONS: &str = "the tab reads the automations the session started";
const UNLISTED_SCRIPT: &str = "the session's automations list the script";
const AUTOMATIONS_DIR: &str = "automations";
const TUI_ONLY_SCRIPT: &str = "on-prompt";
const TUI_ONLY_FILE: &str = "on-prompt.ts";
/// A script whose trigger waits on a prompt, which only a TUI shows.
const TUI_ONLY_SOURCE: &str = r#"export const meta = { name: "on-prompt", description: "Watches the prompts the session shows.", triggers: [{ kind: "needs_input" }] };
"#;
/// A directory of the sandbox only the tab resolved, which the sandbox the tests hand over
/// resolves no more.
const RESUMED_CWD: &str = "resumed";
/// The session whose plan a session stored before plans moved into documents names.
const LEGACY_PLAN_OWNER: &str = "legacy-session";
const LEGACY_PLAN: &str = "# The plan the session was stored with";
const PLAN_EXTENSION: &str = "md";
const WRITE_CALL: &str = "write-1";
const WRITTEN: &str = "notes.txt";
const WRITTEN_CONTENT: &str = "ship it\n";
const RECORDED_WHILE_OFF: &str = "a tab session records its writes only while snapshots are on";

/// A sandbox whose project holds one instruction file, saying `rule`.
pub(super) struct Sandbox {
    subject: &'static str,
    rule: &'static str,
    platform: &'static str,
}

impl Sandbox {
    /// The workspace a tab hands the host for this sandbox, with Caudra running in `host_cwd`.
    pub(super) fn workspace(&self, host_cwd: &Path) -> TabWorkspace {
        let authority = AuthorityIdentity::new(
            SourceTrustAnchor::new(self.subject).unwrap(),
            "authority",
            "workspace",
            "generation",
            "namespace",
        )
        .unwrap();
        let principal = AuthenticatedPrincipalId::new(authority.clone(), self.subject).unwrap();
        let project = ProjectIdentity::new(authority.clone(), ProjectKey::new(PROJECT).unwrap());
        let binding = SessionWorkspaceBinding::new(
            SessionBindingId::new(format!("binding-{}", self.subject)).unwrap(),
            authority.clone(),
            principal,
            project,
        )
        .unwrap();
        let cursor = WorkspaceCursor::new(
            &binding,
            ResourceScope::root(ResourceId::new("root").unwrap()),
            1,
            CwdHandle::new("cwd").unwrap(),
        );
        let project = Arc::new(SandboxProject(self.rule));
        let handle = WorkspaceHandle::new(
            authority,
            WorkspaceCapabilities::from([
                WorkspaceCapability::ProjectAssetsDiscover,
                WorkspaceCapability::ProjectAssetsRead,
            ]),
            WorkspaceServices {
                assets: Some(Arc::clone(&project) as Arc<dyn WorkspaceAssetService>),
                read: Some(project),
                ..WorkspaceServices::default()
            },
        )
        .unwrap();
        let session = WorkspaceSession::new(handle, binding, cursor).unwrap();
        let project_context =
            smol::block_on(load_remote_project_context(&session, FeatureFlags::all())).unwrap();
        TabWorkspace {
            binding: StoredWorkspaceBinding::new_with_cursor(
                session.binding().clone(),
                session.cursor().clone(),
                None,
            )
            .unwrap(),
            session,
            project_context,
            environment: RemoteEnvironment {
                cwd: SANDBOX_CWD.into(),
                platform: self.platform.into(),
            },
            host_cwd: host_cwd.to_path_buf(),
        }
    }
}

/// A sandbox project rooted at [`SANDBOX_CWD`], whose one instruction file holds the text it
/// carries. It reads nothing else.
struct SandboxProject(&'static str);

impl SandboxProject {
    fn instructions(&self) -> ProjectAsset {
        ProjectAsset {
            path: WorkspacePath::new(INSTRUCTIONS_FILE).unwrap(),
            resource_id: ResourceId::new("instructions").unwrap(),
            revision: ResourceRevision::new(ASSET_REVISION).unwrap(),
            kind: ProjectAssetKind::Instructions,
            trust: ProjectAssetTrust::Declarative,
            size_bytes: self.0.len() as u64,
        }
    }
}

#[async_trait]
impl WorkspaceReadService for SandboxProject {
    async fn resolve(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
        _: &WorkspacePath,
    ) -> Result<WorkspaceResource, WorkspaceError> {
        Err(WorkspaceError::Unavailable)
    }

    async fn resolve_directory(
        &self,
        binding: &SessionWorkspaceBinding,
        cursor: &WorkspaceCursor,
        path: &WorkspacePath,
    ) -> Result<ResolvedWorkspaceDirectory, WorkspaceError> {
        if !path.is_root() {
            return Err(WorkspaceError::Unavailable);
        }
        Ok(ResolvedWorkspaceDirectory {
            resource: WorkspaceResource {
                project: binding.project().clone(),
                scope: cursor.scope().clone(),
                path: Some(WorkspacePath::root()),
                kind: ResourceKind::Directory,
                revision: None,
                size_bytes: None,
            },
            cursor: cursor.clone(),
        })
    }

    async fn stat(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
        _: &ResourceSelector,
    ) -> Result<WorkspaceResource, WorkspaceError> {
        Err(WorkspaceError::Unavailable)
    }

    async fn list(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
        _: &ListRequest,
    ) -> Result<ListPage, WorkspaceError> {
        Err(WorkspaceError::Unavailable)
    }

    async fn read_text(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
        _: &ReadTextRequest,
    ) -> Result<TextContent, WorkspaceError> {
        Err(WorkspaceError::Unavailable)
    }

    async fn read_bytes(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
        _: &ReadBytesRequest,
    ) -> Result<ByteContent, WorkspaceError> {
        Err(WorkspaceError::Unavailable)
    }
}

#[async_trait]
impl WorkspaceAssetService for SandboxProject {
    async fn discover(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
    ) -> Result<ProjectAssetManifest, WorkspaceError> {
        Ok(ProjectAssetManifest {
            version: OperationId::new(MANIFEST_VERSION).unwrap(),
            revision: CollectionRevision::new(MANIFEST_REVISION).unwrap(),
            assets: vec![self.instructions()],
            unreadable: Vec::new(),
        })
    }

    async fn read(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
        asset: &ProjectAsset,
        _: u32,
    ) -> Result<ProjectAssetContent, WorkspaceError> {
        Ok(ProjectAssetContent {
            asset: asset.clone(),
            content: self.0.to_owned(),
            truncated: false,
        })
    }
}

/// A session works in the sandbox workspace its tab hands the host: it reads that project's
/// instructions and those of the checkout Caudra runs in, names the sandbox's directory and
/// platform, and is stored against that workspace. Nothing comes from the directory the tab
/// opened, nor from a sandbox the host resolved for it.
#[test_case(false; "host_resolves_its_directory")]
#[test_case(true; "host_resolves_another_sandbox")]
fn a_tab_session_works_in_the_tabs_sandbox_workspace(resolves_sandbox: bool) {
    isolated(|| {
        let checkout = TempDir::new().unwrap();
        fs::write(checkout.path().join(INSTRUCTIONS_FILE), HOST_RULE).unwrap();
        let resolved = RESOLVED_SANDBOX.workspace(checkout.path());
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, move |models| {
            let mut params = params(SELECTED_SPEC, models);
            if resolves_sandbox {
                let resolve = Arc::clone(&params.runtime_resolver);
                params.runtime_resolver = Arc::new(move |cwd, stored| {
                    let mut runtime = resolve(cwd, stored)?;
                    resolved.apply(&mut runtime);
                    Ok(runtime)
                });
            }
            params
        });
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        fs::write(cwd.join(INSTRUCTIONS_FILE), LOCAL_RULE).unwrap();
        let workspace = TAB_SANDBOX.workspace(checkout.path());
        let binding = workspace.binding.clone();
        let tab = TabParams {
            workspace: Some(workspace),
            ..TabParams::default()
        };

        let attachment = open_tab(&host, Open::New { cwd }, tab);
        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        texts_until_reply(
            &attachment.events,
            &mut attachment.events.snapshot.sequence.clone(),
        );
        let system = script.last_system();
        let sent = script.last_sent();
        let id = attachment.events.snapshot.session_id.unwrap();
        host.shutdown();

        let prompt = [system.as_str()]
            .into_iter()
            .chain(said(&sent))
            .collect::<Vec<_>>()
            .join("\n");
        let directory = format!("{WORKING_DIRECTORY_LABEL}{SANDBOX_CWD}\n");
        for expected in [
            TAB_SANDBOX.rule,
            HOST_RULE,
            TAB_SANDBOX.platform,
            &directory,
        ] {
            assert!(prompt.contains(expected), "{expected:?} in {prompt}");
        }
        for absent in [LOCAL_RULE, RESOLVED_SANDBOX.rule, RESOLVED_SANDBOX.platform] {
            assert!(!prompt.contains(absent), "{absent:?} in {prompt}");
        }
        let stored = StoredSession::load(id, &StateDir::resolve().unwrap()).unwrap();
        assert_eq!(stored.workspace_binding(), Some(&binding));
        assert_eq!(stored.cwd, SANDBOX_CWD);
    });
}

/// `params` whose runtime resolver records the stored workspace each call asks it for.
fn recording(
    mut params: AcpParams,
    asked: Arc<Mutex<Vec<Option<StoredWorkspaceBinding>>>>,
) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd, stored| {
        locked(&asked).push(stored.clone());
        resolve(cwd, stored)
    });
    params
}

/// A host whose resolver resolves every directory locally and records what it is asked into
/// `asked`.
fn recording_host(asked: &Arc<Mutex<Vec<Option<StoredWorkspaceBinding>>>>) -> Host {
    let asking = Arc::clone(asked);
    Host::start_with(CONNECTION_BUDGET_BYTES, move |models| {
        recording(params(SELECTED_SPEC, models), asking)
    })
}

/// Whether the resolver was called, and never asked for a stored workspace.
fn asked_for_none(asked: &Mutex<Vec<Option<StoredWorkspaceBinding>>>) -> bool {
    let asked = locked(asked);
    !asked.is_empty() && asked.iter().all(Option::is_none)
}

/// A tab's session opens on the resolver the tab hands over, where the host's own refuses it.
#[test_case(true; "the_tabs_resolver")]
#[test_case(false; "the_hosts_resolver")]
fn a_tab_opens_on_the_resolver_it_hands_over(handed: bool) {
    isolated(|| {
        let resolving = Arc::new(Mutex::new(None));
        let keeping = Arc::clone(&resolving);
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, move |models| {
            let mut params = params(SELECTED_SPEC, models);
            let refusing: AcpRuntimeResolver = Arc::new(|_, _| Err(HOST_REFUSES.to_owned()));
            *locked(&keeping) = Some(mem::replace(&mut params.runtime_resolver, refusing));
            params
        });
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let tab = TabParams {
            resolver: locked(&resolving).clone().filter(|_| handed),
            ..TabParams::default()
        };

        let opened = smol::block_on(host.host.open_native(Open::New { cwd }, tab));
        let refused = opened.as_ref().err().and_then(|error| error.data.clone());
        drop(opened);
        host.shutdown();

        assert_eq!(refused, (!handed).then(|| json!(HOST_REFUSES)));
    });
}

/// A session stored on `workspace`, as a tab working in it leaves one.
fn stored_on(workspace: &TabWorkspace) -> SessionId {
    let mut stored =
        StoredSession::new_with_workspace(SELECTED_SPEC, SANDBOX_CWD, workspace.binding.clone());
    stored.save(&StateDir::resolve().unwrap()).unwrap();
    stored.id
}

/// A tab loads a session stored on a sandbox workspace only when it hands over that workspace,
/// though the host resolves the directory locally, and the host is never asked for one.
#[test_case(TAB_SANDBOX, None; "its_own_workspace")]
#[test_case(RESOLVED_SANDBOX, Some(WORKSPACE_IDENTITY_CHANGED); "another_workspace")]
fn a_tab_loads_a_sandbox_session_only_on_the_workspace_it_was_stored_on(
    handed: Sandbox,
    refusal: Option<&str>,
) {
    isolated(|| {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let host = recording_host(&asked);
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let session = stored_on(&TAB_SANDBOX.workspace(&cwd));
        let tab = TabParams {
            workspace: Some(handed.workspace(&cwd)),
            ..TabParams::default()
        };

        let opened = smol::block_on(host.host.open_native(Open::Load { session, cwd }, tab));
        let loaded = opened
            .as_ref()
            .ok()
            .and_then(|attachment| attachment.events.snapshot.session_id);
        let refused = opened.err().and_then(|error| error.data);
        host.shutdown();

        assert_eq!(loaded, refusal.is_none().then_some(session));
        assert_eq!(refused, refusal.map(|refusal| json!(refusal)));
        assert!(asked_for_none(&asked), "{:?}", locked(&asked));
    });
}

/// A tab's fork of a session the host runs, or one it stored, is stored on the workspace the tab
/// hands over, and the host is never asked for one.
#[test_case(false; "running")]
#[test_case(true; "stored")]
fn a_tab_fork_is_stored_on_the_tabs_workspace(stored: bool) {
    isolated(|| {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let host = recording_host(&asked);
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        if stored {
            let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
            client.response(close);
        }
        let source: SessionId = sid.as_str().unwrap().parse().unwrap();
        let workspace = TAB_SANDBOX.workspace(&cwd);
        let binding = workspace.binding.clone();
        let tab = TabParams {
            workspace: Some(workspace),
            ..TabParams::default()
        };
        locked(&asked).clear();

        let fork = Open::Fork {
            source,
            item_id: None,
            cwd,
        };
        let id = open_tab(&host, fork, tab)
            .events
            .snapshot
            .session_id
            .unwrap();
        host.shutdown();

        let stored = StoredSession::load(id, &StateDir::resolve().unwrap()).unwrap();
        assert_eq!(stored.workspace_binding(), Some(&binding));
        assert_eq!(stored.cwd, SANDBOX_CWD);
        assert!(asked_for_none(&asked), "{:?}", locked(&asked));
    });
}

/// A tab attaches its session in the sandbox directory it resumed it in, which the host never
/// resolves again, where a load resumes the stored session itself and fails on a directory the
/// sandbox no longer resolves.
#[test_case(true; "attached")]
#[test_case(false; "loaded")]
fn an_attached_session_runs_where_its_tab_resumed_it(attached: bool) {
    isolated(|| {
        let spawning = |models: &Models| params(SELECTED_SPEC, models);
        let host = if attached {
            Host::tabs_on(spawning)
        } else {
            Host::start_with(CONNECTION_BUDGET_BYTES, spawning)
        };
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let mut workspace = TAB_SANDBOX.workspace(&cwd);
        workspace.environment.cwd = RESUMED_CWD.into();
        let storage = StateDir::resolve().unwrap();
        let mut session = StoredSession::new_with_workspace(
            SELECTED_SPEC,
            RESUMED_CWD,
            workspace.binding.clone(),
        );
        let id = session.id;
        let open = if attached {
            let lease = Arc::new(SessionLease::acquire(&storage, id).unwrap());
            Open::Attach {
                session: Box::new(session),
                lease,
                cwd,
                plan: None,
            }
        } else {
            session.save(&storage).unwrap();
            Open::Load { session: id, cwd }
        };
        let tab = TabParams {
            workspace: Some(workspace),
            ..TabParams::default()
        };

        let opened = smol::block_on(host.host.open_native(open, tab));
        let working_in = opened
            .as_ref()
            .ok()
            .and_then(|attachment| attachment.events.snapshot.cwd.clone());
        let refused = opened.as_ref().err().map(|error| format!("{error:?}"));
        if let Some(session) = opened.ok().and_then(|attachment| attachment.session) {
            smol::block_on(session.close());
        }
        host.shutdown();

        assert_eq!(working_in, attached.then(|| PathBuf::from(RESUMED_CWD)));
        let unresolved = WorkspaceError::Unavailable.to_string();
        let resolved_again = refused
            .as_ref()
            .is_some_and(|refusal| refusal.contains(&unresolved));
        assert_eq!(resolved_again, !attached, "{refused:?}");
    });
}

/// The plan documents of the project the tab opens in `cwd`, kept beside its own legacy plans.
fn documents(cwd: &Path) -> LocalDocumentStore {
    let project = ProjectKey::new(PROJECT).unwrap();
    LocalDocumentStore::local_with_legacy(StateDir::resolve().unwrap(), cwd, project)
}

/// The plans written in `dir`, past the locks beside them, none where it was never made.
fn plans_in(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |entries| {
        entries
            .filter(|entry| {
                let path = entry.as_ref().unwrap().path();
                path.extension()
                    .is_some_and(|extension| extension == PLAN_EXTENSION)
            })
            .count()
    })
}

/// A session a tab attaches plans where the tab does, so the host leaves the legacy plan it was
/// stored with alone, where a load adopts it into the workspace's documents.
#[test_case(true; "attached")]
#[test_case(false; "loaded")]
fn only_a_loaded_sandbox_session_adopts_its_legacy_plan(attached: bool) {
    isolated(|| {
        let documenting = |models: &Models| {
            let mut params = params(SELECTED_SPEC, models);
            let resolve = Arc::clone(&params.runtime_resolver);
            params.runtime_resolver = Arc::new(move |cwd, stored| {
                let local_documents = Some(Arc::new(documents(&cwd)));
                Ok(AcpRuntime {
                    local_documents,
                    ..resolve(cwd, stored)?
                })
            });
            params
        };
        let host = if attached {
            Host::tabs_on(documenting)
        } else {
            Host::start_with(CONNECTION_BUDGET_BYTES, documenting)
        };
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let documents = documents(&cwd);
        let project = ProjectKey::new(PROJECT).unwrap();
        let legacy = documents
            .create_plan_with_content(&project, LEGACY_PLAN_OWNER, LEGACY_PLAN)
            .unwrap();
        let legacy = documents
            .plan_dir(LEGACY_PLAN_OWNER)
            .join(legacy.as_str())
            .with_extension(PLAN_EXTENSION);
        let workspace = TAB_SANDBOX.workspace(&cwd);
        let storage = StateDir::resolve().unwrap();
        let mut session = StoredSession::new_with_workspace(
            SELECTED_SPEC,
            SANDBOX_CWD,
            workspace.binding.clone(),
        );
        session.meta.plan_path = Some(legacy.to_string_lossy().into_owned());
        session.save(&storage).unwrap();
        let id = session.id;
        let open = if attached {
            Open::Attach {
                session: Box::new(session),
                lease: Arc::new(SessionLease::acquire(&storage, id).unwrap()),
                cwd,
                plan: None,
            }
        } else {
            Open::Load { session: id, cwd }
        };
        let tab = TabParams {
            workspace: Some(workspace),
            ..TabParams::default()
        };

        let attachment = open_tab(&host, open, tab);
        let adopted = plans_in(&documents.plan_dir(SessionRef::from(id).as_str()));
        if let Some(session) = attachment.session {
            smol::block_on(session.close());
        }
        host.shutdown();

        assert_eq!(adopted, usize::from(!attached));
    });
}

/// A session asks the change stores its tab hands the host for the records of the directory it
/// opened in.
#[test]
fn a_tab_session_records_its_changes_in_the_tabs_stores() {
    isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let asking = Arc::clone(&asked);
        let factory: ChangeServiceFactory = Arc::new(move |dir: &Path| {
            locked(&asking).push(dir.to_path_buf());
            None
        });
        let tab = TabParams {
            change_stores: Some(ChangeStores::new(Some(factory))),
            ..TabParams::default()
        };

        let _attachment = open_tab(&host, Open::New { cwd: cwd.clone() }, tab);
        host.shutdown();

        let asked = locked(&asked);
        assert!(asked.contains(&cwd), "{asked:?}");
    });
}

/// A tab session whose turn writes a file records the write in the tab's stores only while
/// snapshots are on.
#[test_case(true; "on")]
#[test_case(false; "off")]
fn a_tab_session_records_its_changes_only_while_snapshots_are_on(enabled: bool) {
    isolated(|| {
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            let mut params = params(SELECTED_SPEC, models);
            let resolve = Arc::clone(&params.runtime_resolver);
            params.runtime_resolver = Arc::new(move |cwd, stored| {
                let runtime = resolve(cwd.clone(), stored)?;
                WorkcellHost::new(&cwd)
                    .map_err(|error| error.to_string())?
                    .register(&runtime.registry)
                    .map_err(|error| error.to_string())?;
                Ok(AcpRuntime {
                    seed_permission_mode: Some(PermissionMode::Yolo),
                    snapshots: SnapshotsConfig {
                        enabled,
                        ..runtime.snapshots
                    },
                    ..runtime
                })
            });
            params
        });
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let service = WorkcellHost::new(&cwd)
            .unwrap()
            .change_service(&cwd, &StateDir::resolve().unwrap());
        let store = Arc::clone(&service);
        let factory: ChangeServiceFactory = Arc::new(move |_: &Path| Some(Arc::clone(&store)));
        let tab = TabParams {
            change_stores: Some(ChangeStores::new(Some(factory))),
            ..TabParams::default()
        };
        script.reply(Reply::FileWrite {
            id: WRITE_CALL,
            path: WRITTEN,
            content: WRITTEN_CONTENT,
        });
        script.reply(Reply::Text(REPLY));

        let attachment = open_tab(&host, Open::New { cwd: cwd.clone() }, tab);
        let id = attachment.events.snapshot.session_id.unwrap();
        queue(&attachment, PROMPT, AgentMode::Build);
        let mut heard = attachment.events.snapshot.sequence;
        texts_until_reply(&attachment.events, &mut heard);
        host.shutdown();
        let index = smol::block_on(fetch_index(service.as_ref(), &holder_of(id).unwrap()));

        assert_eq!(
            fs::read_to_string(cwd.join(WRITTEN)).unwrap(),
            WRITTEN_CONTENT
        );
        assert_eq!(
            index.map(|index| !index.marks.is_empty()),
            Ok(enabled),
            "{RECORDED_WHILE_OFF}"
        );
    });
}

/// `params` whose sessions have automations switched on.
fn automating(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd, stored| {
        let mut runtime = resolve(cwd, stored)?;
        runtime.config.features = FeatureFlags::NONE.with(Feature::Automations);
        Ok(runtime)
    });
    params
}

/// A session's automations run under the limits its tab hands the host, and the tab reads the
/// same automations the session started.
#[test]
fn a_tab_session_runs_its_automations_under_the_tabs_limits() {
    isolated(|| {
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            automating(params(SELECTED_SPEC, models))
        });
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let tab = TabParams {
            automations: Some(AutomationsConfig {
                turns_per_hour: TAB_TURNS_PER_HOUR,
                ..AutomationsConfig::default()
            }),
            ..TabParams::default()
        };

        let attachment = open_tab(&host, Open::New { cwd }, tab);
        let controls = smol::block_on(
            attachment
                .control
                .automation_control(AutomationRequest::Resume),
        );
        let read = attachment.reads.runtimes.automations();
        let read_controls = read.map(|automations| {
            smol::block_on(automations.handle().request(AutomationRequest::Resume))
        });
        host.shutdown();

        for controls in [controls, read_controls.expect(UNREAD_AUTOMATIONS)] {
            let Ok(AutomationResponse::Controls(view)) = controls else {
                panic!("{controls:?}");
            };
            assert_eq!(view.turns_per_hour, TAB_TURNS_PER_HOUR);
        }
    });
}

/// Writes the script only a TUI serves into `config_dir`'s automations.
fn tui_only_script(config_dir: &Path) -> PathBuf {
    let dir = config_dir.join(AUTOMATIONS_DIR);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(TUI_ONLY_FILE);
    fs::write(&path, TUI_ONLY_SOURCE).unwrap();
    path
}

/// The TUI-only script as the automations of the session opened for `tab` list it.
fn listed_script(tab: TabParams) -> AutomationSnapshot {
    let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
        automating(params(SELECTED_SPEC, models))
    });
    let client = host.connect();
    let (cwd, _script) = client.project(PROJECT);
    let attachment = open_tab(&host, Open::New { cwd }, tab);
    let automations = attachment
        .reads
        .runtimes
        .automations()
        .expect(UNREAD_AUTOMATIONS);
    smol::block_on(automations.handle().booted());
    let listed = automations
        .handle()
        .state()
        .find(TUI_ONLY_SCRIPT)
        .cloned()
        .expect(UNLISTED_SCRIPT);
    host.shutdown();
    listed
}

fn refused_in_sdk(availability: &Availability) -> bool {
    matches!(availability, Availability::Invalid { reason } if reason.ends_with(UNAVAILABLE_IN_SDK))
}

/// A tab's session loads its scripts from the config directory the tab hands over, and serves
/// a trigger only a TUI shows when the tab runs as one.
#[test_case(Frontend::Tui, false; "a_tui_tab")]
#[test_case(Frontend::Sdk, true; "an_sdk_tab")]
fn a_tab_session_serves_the_scripts_its_frontend_does(frontend: Frontend, refused: bool) {
    isolated(|| {
        let config = TempDir::new().unwrap();
        let path = tui_only_script(config.path());
        let tab = TabParams {
            automation_launch: TabAutomations {
                frontend,
                user_config_dir: Some(config.path().to_path_buf()),
                ..TabAutomations::default()
            },
            ..TabParams::default()
        };

        let listed = listed_script(tab);

        assert_eq!(
            (listed.path, refused_in_sdk(&listed.availability)),
            (path, refused),
            "{:?}",
            listed.availability
        );
    });
}

/// A session opened without a tab's automation launch runs its scripts as an ACP client's:
/// from the user's own config directory, refusing a trigger only a TUI shows.
#[test]
fn a_default_session_refuses_a_script_only_a_tui_serves() {
    isolated(|| {
        let path = tui_only_script(&paths::config_dir().unwrap());

        let listed = listed_script(TabParams::default());

        assert_eq!(listed.path, path);
        assert!(
            refused_in_sdk(&listed.availability),
            "{:?}",
            listed.availability
        );
    });
}

/// A tab's session arms at launch what the tab's command line asked for.
#[test_case(true; "armed_by_the_tab")]
#[test_case(false; "left_unarmed")]
fn a_tab_session_arms_what_its_tab_launched(launched: bool) {
    isolated(|| {
        let config = TempDir::new().unwrap();
        tui_only_script(config.path());
        let tab = TabParams {
            automation_launch: TabAutomations {
                frontend: Frontend::Tui,
                armings: launched
                    .then(|| ProfileArming {
                        name: TUI_ONLY_SCRIPT.to_owned(),
                        args: None,
                    })
                    .into_iter()
                    .collect(),
                user_config_dir: Some(config.path().to_path_buf()),
            },
            ..TabParams::default()
        };

        let listed = listed_script(tab);

        assert_eq!(listed.armed, launched.then_some(ArmOrigin::Cli));
    });
}

/// A session's autopilot runs under the limits its tab hands the host.
#[test]
fn a_tab_session_runs_autopilot_under_the_tabs_limits() {
    isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let limits = AutopilotConfig {
            max_minutes: Some(TAB_AUTOPILOT_MINUTES),
            ..AutopilotConfig::default()
        };
        let tab = TabParams {
            autopilot: Some(limits.clone()),
            ..TabParams::default()
        };

        let attachment = open_tab(&host, Open::New { cwd }, tab);
        let running = attachment
            .reads
            .autopilot
            .as_ref()
            .map(|autopilot| autopilot.limits());
        host.shutdown();

        assert_eq!(running, Some(limits));
    });
}

/// A host whose user is signed out attaches a tab's session on the model the tab hands over,
/// which needs no account of the host's, and refuses to attach one it would pick the model for.
#[test_case(true; "the_tabs_model")]
#[test_case(false; "the_stored_model")]
fn a_signed_out_host_attaches_a_session_on_the_model_its_tab_hands_over(handed: bool) {
    isolated(|| {
        let host = Host::tabs_on(|models| AcpParams {
            accounts: TestAccounts::new(false),
            ..params(SELECTED_SPEC, models)
        });
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let provider: Arc<dyn Provider> = locked(&host.models)[&cwd].clone();
        let model = handed.then(|| {
            Arc::new(ArcSwap::from_pointee(ModelSlot {
                model: Model::from_spec(SELECTED_SPEC).unwrap(),
                provider,
                home: None,
            }))
        });
        let storage = StateDir::resolve().unwrap();
        let session = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
        let lease = Arc::new(SessionLease::acquire(&storage, session.id).unwrap());
        let attach = Open::Attach {
            session: Box::new(session),
            lease,
            cwd,
            plan: None,
        };
        let tab = TabParams {
            runtime: TabRuntime {
                model,
                ..TabRuntime::default()
            },
            ..TabParams::default()
        };

        let opened = smol::block_on(host.host.open_native(attach, tab));
        let refused = opened.as_ref().err().map(|error| error.code);
        if let Ok(attachment) = opened {
            queue(&attachment, PROMPT, AgentMode::Build);
            script.reply(Reply::Text(REPLY));
            let mut heard = attachment.events.snapshot.sequence;
            texts_until_reply(&attachment.events, &mut heard);
            smol::block_on(attachment.session.unwrap().close());
        }
        host.shutdown();

        assert_eq!(refused, (!handed).then_some(ErrorCode::AuthRequired));
    });
}
