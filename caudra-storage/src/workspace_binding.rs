use std::fmt;

use caudra_workspace::{
    AuthenticatedPrincipalId, AuthorityIdentity, CwdHandle, ProjectIdentity, ProjectKey,
    SessionBindingId, SessionWorkspaceBinding, SourceTrustAnchor, WorkspaceCursor,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const BINDING_VERSION: u32 = 2;
const HASH_DOMAIN: &[u8] = b"caudra.workspace-identity.v1\0";
pub(crate) const LOCAL_SOURCE: &str = "caudra:local:v1";
const MAX_CURSOR_LABEL_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceBindingError {
    #[error("workspace cursor label exceeds {MAX_CURSOR_LABEL_BYTES} bytes")]
    LabelTooLong,
    #[error("workspace cursor label contains a control character")]
    InvalidLabel,
    #[error("workspace identity is inconsistent")]
    IdentityMismatch,
    #[error("unsupported workspace binding version {0}")]
    UnsupportedVersion(u32),
    #[error("only a local workspace binding can be stored")]
    NotLocal,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(into = "StoredWorkspaceBindingWire")]
pub struct StoredWorkspaceBinding {
    binding: SessionWorkspaceBinding,
    cwd_handle: CwdHandle,
    cursor_label: Option<String>,
    cursor: Option<WorkspaceCursor>,
}

#[derive(Serialize, Deserialize)]
struct StoredWorkspaceBindingWire {
    version: u32,
    binding: SessionWorkspaceBinding,
    cwd_handle: CwdHandle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<WorkspaceCursor>,
}

impl StoredWorkspaceBinding {
    pub fn new(
        binding: SessionWorkspaceBinding,
        cwd_handle: CwdHandle,
        cursor_label: Option<String>,
    ) -> Result<Self, WorkspaceBindingError> {
        validate_local(&binding)?;
        validate_label(cursor_label.as_deref())?;
        Ok(Self {
            binding,
            cwd_handle,
            cursor_label,
            cursor: None,
        })
    }

    pub fn new_with_cursor(
        binding: SessionWorkspaceBinding,
        cursor: WorkspaceCursor,
        cursor_label: Option<String>,
    ) -> Result<Self, WorkspaceBindingError> {
        if cursor.binding_id() != binding.binding_id() || cursor.project() != binding.project() {
            return Err(WorkspaceBindingError::IdentityMismatch);
        }
        validate_local(&binding)?;
        validate_label(cursor_label.as_deref())?;
        Ok(Self {
            cwd_handle: cursor.cwd_handle().clone(),
            binding,
            cursor_label,
            cursor: Some(cursor),
        })
    }

    pub fn local_from_cwd(cwd: &str) -> Self {
        let trust_anchor = SourceTrustAnchor::new(LOCAL_SOURCE).expect("valid local source");
        let authority = AuthorityIdentity::new(
            trust_anchor,
            opaque_hash("local-authority", cwd.as_bytes()),
            opaque_hash("local-workspace", cwd.as_bytes()),
            opaque_hash("local-generation", cwd.as_bytes()),
            "local:v1",
        )
        .expect("hashed local authority");
        let principal = AuthenticatedPrincipalId::new(
            authority.clone(),
            opaque_hash("local-principal", cwd.as_bytes()),
        )
        .expect("hashed local principal");
        let project = ProjectIdentity::new(authority.clone(), local_project_key(cwd));
        let binding = SessionWorkspaceBinding::new(
            SessionBindingId::new(opaque_hash("local-binding", cwd.as_bytes()))
                .expect("hashed local binding"),
            authority,
            principal,
            project,
        )
        .expect("consistent local binding");
        Self {
            binding,
            cwd_handle: CwdHandle::new(opaque_hash("local-cursor", cwd.as_bytes()))
                .expect("hashed local cursor"),
            cursor_label: None,
            cursor: None,
        }
    }

    pub fn binding(&self) -> &SessionWorkspaceBinding {
        &self.binding
    }

    pub fn cwd_handle(&self) -> &CwdHandle {
        &self.cwd_handle
    }

    pub fn cursor_label(&self) -> Option<&str> {
        self.cursor_label.as_deref()
    }

    pub fn cursor(&self) -> Option<&WorkspaceCursor> {
        self.cursor.as_ref()
    }

    pub fn with_cursor(&self, cursor: WorkspaceCursor) -> Result<Self, WorkspaceBindingError> {
        Self::new_with_cursor(self.binding.clone(), cursor, self.cursor_label.clone())
    }

    pub fn trust_anchor(&self) -> &SourceTrustAnchor {
        self.binding.authority().trust_anchor()
    }

    pub fn server_id(&self) -> &str {
        self.binding.authority().server_id()
    }

    pub fn workspace_id(&self) -> &str {
        self.binding.authority().workspace_id()
    }

    pub fn workspace_generation(&self) -> &str {
        self.binding.authority().workspace_generation()
    }

    pub fn resource_namespace_version(&self) -> &str {
        self.binding.authority().resource_namespace_version()
    }

    pub fn authority_storage_key(&self) -> String {
        opaque_hash(
            "durable-authority",
            &serde_json::to_vec(self.binding.authority())
                .expect("authority identity serialization cannot fail"),
        )
    }

    pub fn matches_authority_storage_key(&self, key: &str) -> bool {
        self.authority_storage_key() == key
            || self.binding.authority().legacy_local_authority_id() == Some(key)
    }

    pub fn principal_id(&self) -> &str {
        self.binding.principal().subject()
    }

    pub fn project_key(&self) -> &ProjectKey {
        self.binding.project().key()
    }

    pub fn same_workspace_identity(&self, other: &Self) -> bool {
        self.trust_anchor() == other.trust_anchor()
            && self.binding.authority() == other.binding.authority()
            && self.principal_id() == other.principal_id()
            && self.project_key() == other.project_key()
    }

    /// Names the change store a session records in. Equal exactly when
    /// [`Self::same_workspace_identity`] holds.
    pub fn change_store_key(&self) -> String {
        opaque_hash(
            "change-store",
            &serde_json::to_vec(&(
                self.binding.authority(),
                self.principal_id(),
                self.project_key(),
            ))
            .expect("workspace identity serialization cannot fail"),
        )
    }
}

impl fmt::Debug for StoredWorkspaceBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredWorkspaceBinding")
            .field("binding", &self.binding)
            .field("cwd_handle", &self.cwd_handle)
            .field(
                "cursor_label",
                &self.cursor_label.as_ref().map(|_| "<redacted>"),
            )
            .field("cursor", &self.cursor)
            .finish()
    }
}

impl From<StoredWorkspaceBinding> for StoredWorkspaceBindingWire {
    fn from(binding: StoredWorkspaceBinding) -> Self {
        Self {
            version: BINDING_VERSION,
            binding: binding.binding,
            cwd_handle: binding.cwd_handle,
            cursor_label: binding.cursor_label,
            cursor: binding.cursor,
        }
    }
}

impl<'de> Deserialize<'de> for StoredWorkspaceBinding {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = StoredWorkspaceBindingWire::deserialize(deserializer)?;
        if !matches!(wire.version, 1 | BINDING_VERSION) {
            return Err(serde::de::Error::custom(
                WorkspaceBindingError::UnsupportedVersion(wire.version),
            ));
        }
        match wire.cursor {
            Some(cursor) if cursor.cwd_handle() != &wire.cwd_handle => Err(
                serde::de::Error::custom(WorkspaceBindingError::IdentityMismatch),
            ),
            Some(cursor) => Self::new_with_cursor(wire.binding, cursor, wire.cursor_label)
                .map_err(serde::de::Error::custom),
            None => Self::new(wire.binding, wire.cwd_handle, wire.cursor_label)
                .map_err(serde::de::Error::custom),
        }
    }
}

fn validate_local(binding: &SessionWorkspaceBinding) -> Result<(), WorkspaceBindingError> {
    if binding.authority().trust_anchor().as_str() == LOCAL_SOURCE {
        Ok(())
    } else {
        Err(WorkspaceBindingError::NotLocal)
    }
}

fn validate_label(label: Option<&str>) -> Result<(), WorkspaceBindingError> {
    let Some(label) = label else {
        return Ok(());
    };
    if label.len() > MAX_CURSOR_LABEL_BYTES {
        return Err(WorkspaceBindingError::LabelTooLong);
    }
    if label.chars().any(char::is_control) {
        return Err(WorkspaceBindingError::InvalidLabel);
    }
    Ok(())
}

/// The project key [`StoredWorkspaceBinding::local_from_cwd`] gives `cwd`.
pub(crate) fn local_project_key(cwd: &str) -> ProjectKey {
    ProjectKey::new(opaque_hash("local-project", cwd.as_bytes())).expect("hashed local project")
}

pub(crate) fn opaque_hash(purpose: &str, value: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(HASH_DOMAIN);
    hasher.update((purpose.len() as u64).to_be_bytes());
    hasher.update(purpose.as_bytes());
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value);
    bs58::encode(hasher.finalize()).into_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    const MISSING_CWD: &str = "/definitely/missing/workspace";
    const REMOTE_SOURCE: &str = "https://remote.example";
    const OLD_SANDBOX_RECORD: &str = "sbx_7Kq2mN4pR8sT1vW3xY5zA6";

    fn downgrade_local_authorities(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Array(values) => {
                for value in values {
                    downgrade_local_authorities(value);
                }
            }
            serde_json::Value::Object(fields) if fields.contains_key("server_id") => {
                let trust_anchor = fields.remove("trust_anchor").unwrap();
                let authority_id = fields.remove("server_id").unwrap();
                fields.clear();
                fields.insert("trust_anchor".into(), trust_anchor);
                fields.insert("authority_id".into(), authority_id);
            }
            serde_json::Value::Object(fields) => {
                for value in fields.values_mut() {
                    downgrade_local_authorities(value);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn legacy_local_binding_is_deterministic_without_touching_the_path() {
        let first = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);
        let second = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);

        assert_eq!(first, second);
        assert!(!format!("{first:?}").contains(MISSING_CWD));
        assert!(!serde_json::to_string(&first).unwrap().contains(MISSING_CWD));
    }

    #[test]
    fn hash_purposes_separate_opaque_identifiers() {
        let binding = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);

        assert_ne!(
            binding.binding().binding_id().as_str(),
            binding.cwd_handle().as_str()
        );
        assert_ne!(binding.project_key().as_str(), binding.principal_id());
    }

    #[test]
    fn serialized_binding_is_versioned_and_rejects_unknown_versions() {
        let binding = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);
        let mut value = serde_json::to_value(&binding).unwrap();
        assert_eq!(value["version"], BINDING_VERSION);
        value["version"] = serde_json::json!(BINDING_VERSION + 1);

        assert!(serde_json::from_value::<StoredWorkspaceBinding>(value).is_err());
    }

    #[test_case(1, None; "old_version")]
    #[test_case(BINDING_VERSION, None; "current_version")]
    #[test_case(BINDING_VERSION, Some(OLD_SANDBOX_RECORD); "with_a_sandbox_record")]
    fn a_remote_binding_is_refused(version: u32, sandbox_record: Option<&str>) {
        let serialized =
            serde_json::to_string(&StoredWorkspaceBinding::local_from_cwd(MISSING_CWD))
                .unwrap()
                .replace(LOCAL_SOURCE, REMOTE_SOURCE);
        let mut value: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        value["version"] = serde_json::json!(version);
        if let Some(record) = sandbox_record {
            value["sandbox_record"] = serde_json::json!(record);
        }

        let error = serde_json::from_value::<StoredWorkspaceBinding>(value).unwrap_err();

        assert_eq!(
            error.to_string(),
            WorkspaceBindingError::NotLocal.to_string()
        );
    }

    #[test]
    fn old_local_workspace_bindings_still_load_with_their_existing_storage_key() {
        let binding = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);
        let legacy_key = binding.binding().authority().server_id().to_owned();
        let mut value = serde_json::to_value(binding).unwrap();
        value["version"] = serde_json::json!(1);
        downgrade_local_authorities(&mut value);

        let restored: StoredWorkspaceBinding = serde_json::from_value(value).unwrap();

        assert!(restored.matches_authority_storage_key(&legacy_key));
        let current_key = restored.authority_storage_key();
        let rewritten: StoredWorkspaceBinding =
            serde_json::from_str(&serde_json::to_string(&restored).unwrap()).unwrap();
        assert!(rewritten.matches_authority_storage_key(&current_key));
        assert!(restored.same_workspace_identity(&rewritten));
    }
}
