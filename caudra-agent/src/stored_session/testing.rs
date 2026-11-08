use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use caudra_workspace::{
    AuthenticatedPrincipalId, AuthorityIdentity, ByteContent, CollectionRevision, CwdHandle,
    ListPage, ListRequest, OperationId, ProjectAsset, ProjectAssetContent, ProjectAssetKind,
    ProjectAssetManifest, ProjectAssetTrust, ProjectIdentity, ProjectKey, ReadBytesRequest,
    ReadTextRequest, ResolvedWorkspaceDirectory, ResourceId, ResourceKind, ResourceRevision,
    ResourceScope, ResourceSelector, SessionBindingId, SessionWorkspaceBinding, SourceTrustAnchor,
    TextContent, WorkspaceAssetService, WorkspaceCursor, WorkspaceError, WorkspaceHandle,
    WorkspacePath, WorkspaceReadService, WorkspaceResource, WorkspaceServices, WorkspaceSession,
};
use flume::Receiver;

/// A remote workspace that resolves every directory under its root and
/// serves one workflow asset, `source`, when it is not empty.
pub struct ResumeService {
    pub revision: AtomicUsize,
    pub requested: Mutex<Vec<(String, String)>>,
    source: &'static str,
    gate: Option<Receiver<WorkspaceError>>,
}

impl ResumeService {
    /// Waits until every sender of the gate is gone, or fails with the error one sends.
    async fn pass(&self) -> Result<(), WorkspaceError> {
        match &self.gate {
            Some(gate) => gate.recv_async().await.map_or(Ok(()), Err),
            None => Ok(()),
        }
    }

    fn path(
        &self,
        binding: &SessionWorkspaceBinding,
        cursor: &WorkspaceCursor,
    ) -> Result<String, WorkspaceError> {
        if cursor.binding_id() != binding.binding_id() {
            return Err(WorkspaceError::IdentityMismatch);
        }
        cursor
            .cwd_handle()
            .as_str()
            .strip_prefix(&format!("{}@", binding.binding_id().as_str()))
            .map(str::to_owned)
            .ok_or(WorkspaceError::StaleCursor)
    }

    fn asset(&self) -> ProjectAsset {
        ProjectAsset {
            path: WorkspacePath::new(".caudra/workflows/echo.ts").unwrap(),
            resource_id: ResourceId::new("workflow-echo").unwrap(),
            revision: ResourceRevision::new(format!(
                "revision-{}-{}",
                self.source.len(),
                self.revision.load(Ordering::SeqCst)
            ))
            .unwrap(),
            kind: ProjectAssetKind::Workflow,
            trust: ProjectAssetTrust::ClientApprovalRequired,
            size_bytes: self.source.len() as u64,
        }
    }
}

#[async_trait]
impl WorkspaceReadService for ResumeService {
    async fn resolve_directory(
        &self,
        binding: &SessionWorkspaceBinding,
        cursor: &WorkspaceCursor,
        path: &WorkspacePath,
    ) -> Result<ResolvedWorkspaceDirectory, WorkspaceError> {
        self.pass().await?;
        let cwd = self.path(binding, cursor)?;
        self.requested
            .lock()
            .unwrap()
            .push((binding.binding_id().as_str().into(), path.to_string()));
        let logical = if path.is_root() {
            cwd
        } else if cwd == "." {
            path.to_string()
        } else {
            format!("{cwd}/{path}")
        };
        let scope = if path.is_root() {
            cursor.scope().clone()
        } else {
            let mut ancestors = cursor.scope().ancestors().to_vec();
            ancestors.push(cursor.scope().resource_id().clone());
            ResourceScope::new(
                ancestors,
                ResourceId::new(format!("resource:{logical}")).unwrap(),
            )
            .unwrap()
        };
        Ok(ResolvedWorkspaceDirectory {
            resource: WorkspaceResource {
                project: binding.project().clone(),
                scope: scope.clone(),
                path: Some(WorkspacePath::new(&logical).unwrap()),
                kind: ResourceKind::Directory,
                revision: None,
                size_bytes: None,
            },
            cursor: WorkspaceCursor::new(
                binding,
                scope,
                cursor.generation(),
                CwdHandle::new(format!("{}@{logical}", binding.binding_id().as_str())).unwrap(),
            ),
        })
    }
    async fn resolve(
        &self,
        binding: &SessionWorkspaceBinding,
        cursor: &WorkspaceCursor,
        path: &WorkspacePath,
    ) -> Result<WorkspaceResource, WorkspaceError> {
        Ok(self
            .resolve_directory(binding, cursor, path)
            .await?
            .resource)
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
impl WorkspaceAssetService for ResumeService {
    async fn discover(
        &self,
        binding: &SessionWorkspaceBinding,
        cursor: &WorkspaceCursor,
    ) -> Result<ProjectAssetManifest, WorkspaceError> {
        self.pass().await?;
        self.path(binding, cursor)?;
        Ok(ProjectAssetManifest {
            version: OperationId::new("project-assets.v1").unwrap(),
            revision: CollectionRevision::new(format!(
                "revision-{}-{}",
                self.source.len(),
                self.revision.load(Ordering::SeqCst)
            ))
            .unwrap(),
            assets: if self.source.is_empty() {
                Vec::new()
            } else {
                vec![self.asset()]
            },
            unreadable: Vec::new(),
        })
    }
    async fn read(
        &self,
        binding: &SessionWorkspaceBinding,
        cursor: &WorkspaceCursor,
        asset: &ProjectAsset,
        _: u32,
    ) -> Result<ProjectAssetContent, WorkspaceError> {
        self.path(binding, cursor)?;
        Ok(ProjectAssetContent {
            asset: asset.clone(),
            content: self.source.into(),
            truncated: false,
        })
    }
}

pub fn remote_workspace(id: &str, source: &'static str) -> (WorkspaceSession, Arc<ResumeService>) {
    workspace_behind(id, source, None)
}

/// [`remote_workspace`] whose directory and asset calls wait on `gate`, as a
/// slow network would.
pub fn gated_remote_workspace(
    id: &str,
    source: &'static str,
    gate: Receiver<WorkspaceError>,
) -> (WorkspaceSession, Arc<ResumeService>) {
    workspace_behind(id, source, Some(gate))
}

fn workspace_behind(
    id: &str,
    source: &'static str,
    gate: Option<Receiver<WorkspaceError>>,
) -> (WorkspaceSession, Arc<ResumeService>) {
    let authority = AuthorityIdentity::new(
        SourceTrustAnchor::new("https://resume.example").unwrap(),
        "server",
        "workspace",
        "generation",
        "namespace",
    )
    .unwrap();
    let binding = SessionWorkspaceBinding::new(
        SessionBindingId::new(id).unwrap(),
        authority.clone(),
        AuthenticatedPrincipalId::new(authority.clone(), "principal").unwrap(),
        ProjectIdentity::new(authority.clone(), ProjectKey::new("project").unwrap()),
    )
    .unwrap();
    let cursor = WorkspaceCursor::new(
        &binding,
        ResourceScope::root(ResourceId::new("resource:.").unwrap()),
        1,
        CwdHandle::new(format!("{id}@.")).unwrap(),
    );
    let service = Arc::new(ResumeService {
        revision: AtomicUsize::new(1),
        requested: Mutex::new(Vec::new()),
        source,
        gate,
    });
    let workspace = WorkspaceHandle::new(
        authority,
        Default::default(),
        WorkspaceServices {
            read: Some(service.clone()),
            assets: Some(service.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    (
        WorkspaceSession::new(workspace, binding, cursor).unwrap(),
        service,
    )
}
