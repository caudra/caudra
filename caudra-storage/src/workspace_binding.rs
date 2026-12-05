use std::fmt;

use caudra_workspace::ProjectKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const BINDING_VERSION: u32 = 2;
const AUTHORITY_IDENTITY_VERSION: u32 = 2;
const HASH_DOMAIN: &[u8] = b"caudra.workspace-identity.v1\0";
pub(crate) const LOCAL_SOURCE: &str = "caudra:local:v1";
const LOCAL_NAMESPACE: &str = "local:v1";
const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_TRUST_ANCHOR_BYTES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum WorkspaceBindingError {
    #[error("workspace identifier must be 1 to {0} bytes without control characters")]
    InvalidIdentifier(usize),
    #[error("workspace identity is inconsistent")]
    IdentityMismatch,
    #[error("unsupported workspace binding version {0}")]
    UnsupportedVersion(u32),
    #[error("unsupported workspace authority version {0}")]
    UnsupportedAuthorityVersion(u32),
    #[error("only a local workspace binding can be stored")]
    NotLocal,
}

/// A stored identifier of at most `MAX` bytes. Its debug output never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct Identifier<const MAX: usize>(String);

type OpaqueId = Identifier<MAX_IDENTIFIER_BYTES>;
type TrustAnchor = Identifier<MAX_TRUST_ANCHOR_BYTES>;

impl<const MAX: usize> TryFrom<String> for Identifier<MAX> {
    type Error = WorkspaceBindingError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.is_empty() || value.len() > MAX || value.chars().any(char::is_control) {
            return Err(WorkspaceBindingError::InvalidIdentifier(MAX));
        }
        Ok(Self(value))
    }
}

impl<const MAX: usize> From<Identifier<MAX>> for String {
    fn from(identifier: Identifier<MAX>) -> Self {
        identifier.0
    }
}

impl<const MAX: usize> fmt::Debug for Identifier<MAX> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<opaque>")
    }
}

/// The workspace identity a session was created with, which no later save may
/// change. The stored form keeps the shape remote workspaces once shared, so
/// older builds still read the rows this one writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(into = "StoredWorkspaceBindingWire")]
pub struct StoredWorkspaceBinding {
    binding: Binding,
    cwd_handle: OpaqueId,
}

#[derive(Serialize, Deserialize)]
struct StoredWorkspaceBindingWire {
    version: u32,
    binding: Binding,
    cwd_handle: OpaqueId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Binding {
    binding_id: OpaqueId,
    authority: Authority,
    principal: Principal,
    project: Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "AuthorityWire")]
struct Authority {
    version: u32,
    trust_anchor: TrustAnchor,
    server_id: OpaqueId,
    workspace_id: OpaqueId,
    workspace_generation: OpaqueId,
    resource_namespace_version: OpaqueId,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AuthorityWire {
    Current(CurrentAuthority),
    Legacy(LegacyAuthority),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentAuthority {
    version: u32,
    trust_anchor: TrustAnchor,
    server_id: OpaqueId,
    workspace_id: OpaqueId,
    workspace_generation: OpaqueId,
    resource_namespace_version: OpaqueId,
}

/// Version 1 bindings named their authority by one id.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyAuthority {
    trust_anchor: TrustAnchor,
    authority_id: OpaqueId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Principal {
    authority: Authority,
    subject: OpaqueId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Project {
    authority: Authority,
    key: ProjectKey,
}

impl TryFrom<AuthorityWire> for Authority {
    type Error = WorkspaceBindingError;

    fn try_from(wire: AuthorityWire) -> Result<Self, Self::Error> {
        match wire {
            AuthorityWire::Current(current) if current.version == AUTHORITY_IDENTITY_VERSION => {
                Ok(Self {
                    version: current.version,
                    trust_anchor: current.trust_anchor,
                    server_id: current.server_id,
                    workspace_id: current.workspace_id,
                    workspace_generation: current.workspace_generation,
                    resource_namespace_version: current.resource_namespace_version,
                })
            }
            AuthorityWire::Current(current) => Err(
                WorkspaceBindingError::UnsupportedAuthorityVersion(current.version),
            ),
            AuthorityWire::Legacy(legacy) => Ok(Self {
                version: AUTHORITY_IDENTITY_VERSION,
                trust_anchor: legacy.trust_anchor,
                server_id: legacy.authority_id.clone(),
                workspace_id: legacy.authority_id.clone(),
                workspace_generation: legacy.authority_id,
                resource_namespace_version: Identifier(LOCAL_NAMESPACE.to_owned()),
            }),
        }
    }
}

impl StoredWorkspaceBinding {
    pub fn local_from_cwd(cwd: &str) -> Self {
        let hash = |purpose| Identifier(opaque_hash(purpose, cwd.as_bytes()));
        let authority = Authority {
            version: AUTHORITY_IDENTITY_VERSION,
            trust_anchor: Identifier(LOCAL_SOURCE.to_owned()),
            server_id: hash("local-authority"),
            workspace_id: hash("local-workspace"),
            workspace_generation: hash("local-generation"),
            resource_namespace_version: Identifier(LOCAL_NAMESPACE.to_owned()),
        };
        Self {
            binding: Binding {
                binding_id: hash("local-binding"),
                principal: Principal {
                    authority: authority.clone(),
                    subject: hash("local-principal"),
                },
                project: Project {
                    authority: authority.clone(),
                    key: local_project_key(cwd),
                },
                authority,
            },
            cwd_handle: hash("local-cursor"),
        }
    }

    pub(crate) fn trust_anchor(&self) -> &str {
        &self.binding.authority.trust_anchor.0
    }

    pub(crate) fn cwd_handle(&self) -> &str {
        &self.cwd_handle.0
    }

    /// The `workspace_authority` value schema 7 backfilled, which schema 66
    /// drops again.
    pub(crate) fn authority_storage_key(&self) -> String {
        opaque_hash(
            "durable-authority",
            &serde_json::to_vec(&self.binding.authority)
                .expect("authority identity serialization cannot fail"),
        )
    }

    pub(crate) fn principal_id(&self) -> &str {
        &self.binding.principal.subject.0
    }

    pub(crate) fn project_key(&self) -> &ProjectKey {
        &self.binding.project.key
    }

    pub(crate) fn same_workspace_identity(&self, other: &Self) -> bool {
        self.binding.authority == other.binding.authority
            && self.principal_id() == other.principal_id()
            && self.project_key() == other.project_key()
    }
}

impl From<StoredWorkspaceBinding> for StoredWorkspaceBindingWire {
    fn from(binding: StoredWorkspaceBinding) -> Self {
        Self {
            version: BINDING_VERSION,
            binding: binding.binding,
            cwd_handle: binding.cwd_handle,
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
        let binding = wire.binding;
        if binding.principal.authority != binding.authority
            || binding.project.authority != binding.authority
        {
            return Err(serde::de::Error::custom(
                WorkspaceBindingError::IdentityMismatch,
            ));
        }
        if binding.authority.trust_anchor.0 != LOCAL_SOURCE {
            return Err(serde::de::Error::custom(WorkspaceBindingError::NotLocal));
        }
        Ok(Self {
            binding,
            cwd_handle: wire.cwd_handle,
        })
    }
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
    const MISSING_CWD_BINDING: &str = r#"{"version":2,"binding":{"binding_id":"2JC4yJrDChH1jdyFUD7s52xBYbac3AJtgCbmYmaRQq6o","authority":{"version":2,"trust_anchor":"caudra:local:v1","server_id":"BvUPQnKAkFT4sRy3qpfMyhvm6XHa72Xo94YhyJiXpMpP","workspace_id":"AZxp8poyNGKFok3U1RCcAbSmA5NW2hkaMNn6JHjC5yDf","workspace_generation":"Gzs48K7RDLTZMSjXRKGn7Bzjz6AjgWg8SvFZ175fTp5t","resource_namespace_version":"local:v1"},"principal":{"authority":{"version":2,"trust_anchor":"caudra:local:v1","server_id":"BvUPQnKAkFT4sRy3qpfMyhvm6XHa72Xo94YhyJiXpMpP","workspace_id":"AZxp8poyNGKFok3U1RCcAbSmA5NW2hkaMNn6JHjC5yDf","workspace_generation":"Gzs48K7RDLTZMSjXRKGn7Bzjz6AjgWg8SvFZ175fTp5t","resource_namespace_version":"local:v1"},"subject":"CZr8Rnet1oM8myu7cS95jFA1h6XK2RBn4TBMEvY565Um"},"project":{"authority":{"version":2,"trust_anchor":"caudra:local:v1","server_id":"BvUPQnKAkFT4sRy3qpfMyhvm6XHa72Xo94YhyJiXpMpP","workspace_id":"AZxp8poyNGKFok3U1RCcAbSmA5NW2hkaMNn6JHjC5yDf","workspace_generation":"Gzs48K7RDLTZMSjXRKGn7Bzjz6AjgWg8SvFZ175fTp5t","resource_namespace_version":"local:v1"},"key":"D3bVhsGr1rCgkpcZvmRZCEDrKVjDPLoYHvXU6FTzcQWP"}},"cwd_handle":"CNpjGB1PM9VuFj6FdmtQPoVi1ep6bCqhFmq9xNyWqyhG"}"#;
    const MISSING_CWD_AUTHORITY_KEY: &str = "Fb59JzFHE5PbfYsvHZuie5yEMfffGeKk4g9XpBwixLbh";
    const IDENTIFIER_SHOWN: &str = "debug output must not show a stored identifier";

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
        assert!(!serde_json::to_string(&first).unwrap().contains(MISSING_CWD));
    }

    #[test]
    fn a_local_binding_keeps_its_stored_form_and_keys() {
        let binding = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);

        assert_eq!(
            serde_json::to_string(&binding).unwrap(),
            MISSING_CWD_BINDING
        );
        assert_eq!(binding.authority_storage_key(), MISSING_CWD_AUTHORITY_KEY);
        assert_eq!(
            serde_json::from_str::<StoredWorkspaceBinding>(MISSING_CWD_BINDING).unwrap(),
            binding
        );
    }

    #[test]
    fn debug_output_shows_no_identifier() {
        let binding = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);
        let debug = format!("{binding:?}");

        for identifier in [
            binding.binding.binding_id.0.as_str(),
            binding.trust_anchor(),
            binding.binding.authority.server_id.0.as_str(),
            binding.principal_id(),
            binding.project_key().as_str(),
            binding.cwd_handle(),
        ] {
            assert!(!debug.contains(identifier), "{IDENTIFIER_SHOWN}");
        }
    }

    #[test_case(&["binding", "binding_id"] ; "binding_id")]
    #[test_case(&["cwd_handle"] ; "cwd_handle")]
    #[test_case(&["binding", "principal", "subject"] ; "subject")]
    fn an_empty_identifier_is_refused(field: &[&str]) {
        let mut value =
            serde_json::to_value(StoredWorkspaceBinding::local_from_cwd(MISSING_CWD)).unwrap();
        let target = field.iter().fold(&mut value, |value, key| &mut value[*key]);
        *target = serde_json::json!("");

        let error = serde_json::from_value::<StoredWorkspaceBinding>(value).unwrap_err();

        assert_eq!(
            error.to_string(),
            WorkspaceBindingError::InvalidIdentifier(MAX_IDENTIFIER_BYTES).to_string()
        );
    }

    #[test]
    fn an_authority_of_an_unknown_version_is_refused() {
        let mut value =
            serde_json::to_value(StoredWorkspaceBinding::local_from_cwd(MISSING_CWD)).unwrap();
        value["binding"]["authority"]["version"] =
            serde_json::json!(AUTHORITY_IDENTITY_VERSION + 1);

        let error = serde_json::from_value::<StoredWorkspaceBinding>(value).unwrap_err();

        assert_eq!(
            error.to_string(),
            WorkspaceBindingError::UnsupportedAuthorityVersion(AUTHORITY_IDENTITY_VERSION + 1)
                .to_string()
        );
    }

    #[test]
    fn a_legacy_authority_with_a_version_is_refused() {
        let mut value =
            serde_json::to_value(StoredWorkspaceBinding::local_from_cwd(MISSING_CWD)).unwrap();
        value["version"] = serde_json::json!(1);
        downgrade_local_authorities(&mut value);
        value["binding"]["authority"]["version"] =
            serde_json::json!(AUTHORITY_IDENTITY_VERSION + 1);

        assert!(serde_json::from_value::<StoredWorkspaceBinding>(value).is_err());
    }

    #[test]
    fn hash_purposes_separate_opaque_identifiers() {
        let binding = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);

        assert_ne!(binding.binding.binding_id.0, binding.cwd_handle());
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
    fn old_local_workspace_bindings_still_load() {
        let binding = StoredWorkspaceBinding::local_from_cwd(MISSING_CWD);
        let legacy_id = binding.binding.authority.server_id.0.clone();
        let mut value = serde_json::to_value(binding).unwrap();
        value["version"] = serde_json::json!(1);
        downgrade_local_authorities(&mut value);

        let restored: StoredWorkspaceBinding = serde_json::from_value(value).unwrap();

        assert_eq!(restored.binding.authority.workspace_generation.0, legacy_id);
        let rewritten: StoredWorkspaceBinding =
            serde_json::from_str(&serde_json::to_string(&restored).unwrap()).unwrap();
        assert!(restored.same_workspace_identity(&rewritten));
    }
}
