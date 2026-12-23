use std::collections::BTreeMap;

use caudra_config::{ToolKey, global_config_dir};
use caudra_storage::permission_config_trust::{
    approve_read_only_vouch, read_only_vouches, revoke_read_only_vouch,
};
use serde_json::json;
use tracing::warn;

use super::{PermissionManager, PermissionPolicyError, PermissionSubject, canonical_json_sha256};
use crate::mcp::config::global_server_authority;

const STORAGE_DISABLED: &str = "persistent storage is disabled";
const NOT_APPROVABLE: &str = "the global mcp.toml does not define this server";

/// A `read_only` entry of the global permissions.toml, and whether its
/// approval in /permissions still covers what it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOnlyVouch {
    pub tool: ToolKey,
    /// What an approval binds to, or `None` for an MCP server the global
    /// mcp.toml does not define, which nothing can approve.
    digest: Option<String>,
    pub approved: bool,
}

impl ReadOnlyVouch {
    pub fn approvable(&self) -> bool {
        self.digest.is_some()
    }

    /// A vouch for front-end tests, which cannot reach a manager's bindings.
    #[cfg(debug_assertions)]
    pub fn fixture(tool: ToolKey, approvable: bool, approved: bool) -> Self {
        Self {
            tool,
            digest: approvable.then(|| vouch_digest(&ToolKey::Wildcard, None)),
            approved,
        }
    }
}

impl PermissionManager {
    /// Every vouch the global permissions.toml makes, a plugin tool bound to
    /// its name and an MCP tool or server to its global definition.
    pub fn read_only_vouches(&self) -> Vec<ReadOnlyVouch> {
        let global = global_config_dir();
        self.read_only_vouches_with(|server| {
            global
                .as_deref()
                .and_then(|dir| global_server_authority(dir, server))
        })
    }

    pub(crate) fn read_only_vouches_with(
        &self,
        global_authority: impl Fn(&str) -> Option<String>,
    ) -> Vec<ReadOnlyVouch> {
        let approved = self.approved_read_only_vouches();
        self.configured()
            .read_only_tools
            .iter()
            .map(|tool| {
                let digest = match tool {
                    ToolKey::McpServer { server } | ToolKey::McpTool { server, .. } => {
                        global_authority(server)
                            .map(|authority| vouch_digest(tool, Some(&authority)))
                    }
                    _ => Some(vouch_digest(tool, None)),
                };
                ReadOnlyVouch {
                    approved: digest.is_some()
                        && approved.get(&tool.to_string()) == digest.as_ref(),
                    tool: tool.clone(),
                    digest,
                }
            })
            .collect()
    }

    pub fn approve_read_only_vouch(
        &self,
        vouch: &ReadOnlyVouch,
    ) -> Result<(), PermissionPolicyError> {
        let digest = vouch
            .digest
            .as_deref()
            .ok_or_else(|| PermissionPolicyError(NOT_APPROVABLE.into()))?;
        let policy = self
            .policy
            .as_ref()
            .ok_or_else(|| PermissionPolicyError(STORAGE_DISABLED.into()))?;
        approve_read_only_vouch(&policy.state_dir, &vouch.tool.to_string(), digest)
            .map_err(|error| PermissionPolicyError(error.to_string()))?;
        self.notify_policy_changed("");
        Ok(())
    }

    pub fn revoke_read_only_vouch(&self, tool: &ToolKey) -> Result<(), PermissionPolicyError> {
        let policy = self
            .policy
            .as_ref()
            .ok_or_else(|| PermissionPolicyError(STORAGE_DISABLED.into()))?;
        revoke_read_only_vouch(&policy.state_dir, &tool.to_string())
            .map_err(|error| PermissionPolicyError(error.to_string()))?;
        self.notify_policy_changed("");
        Ok(())
    }

    /// Whether an approved vouch covers the tool `subject` runs: a plugin tool
    /// by name, or an MCP tool whose server runs the global definition that
    /// was approved. Only mode gates ask. Rules, prompts and change records
    /// still treat the tool as it registered.
    pub fn vouches_read_only(&self, subject: &PermissionSubject) -> bool {
        match subject {
            PermissionSubject::Lua { tool, .. } => {
                self.vouched(vec![(ToolKey::Native(tool.as_str().into()), None)])
            }
            PermissionSubject::Mcp {
                server,
                authority,
                tool,
                ..
            } => self.vouches_mcp_read_only(server, tool, authority),
            _ => false,
        }
    }

    /// Whether the user picked the MCP server `server` for this run, which consents to its calls.
    pub fn picked(&self, server: &str) -> bool {
        self.project()
            .picked_servers
            .iter()
            .any(|picked| picked == server)
    }

    /// Whether an approved vouch covers `tool` of the MCP server `server` running under
    /// `authority`, the tool named alone or with every tool of its server, or the user picked
    /// `server` for this run.
    pub fn vouches_mcp_read_only(&self, server: &str, tool: &str, authority: &str) -> bool {
        if self.picked(server) {
            return true;
        }
        self.vouched(vec![
            (
                ToolKey::McpTool {
                    server: server.into(),
                    tool: tool.into(),
                },
                Some(authority),
            ),
            (
                ToolKey::McpServer {
                    server: server.into(),
                },
                Some(authority),
            ),
        ])
    }

    fn vouched(&self, candidates: Vec<(ToolKey, Option<&str>)>) -> bool {
        let vouched: Vec<_> = {
            let configured = self.configured();
            candidates
                .into_iter()
                .filter(|(tool, _)| configured.read_only_tools.contains(tool))
                .collect()
        };
        if vouched.is_empty() {
            return false;
        }
        let approved = self.approved_read_only_vouches();
        vouched.iter().any(|(tool, authority)| {
            approved.get(&tool.to_string()) == Some(&vouch_digest(tool, *authority))
        })
    }

    fn approved_read_only_vouches(&self) -> BTreeMap<String, String> {
        let Some(policy) = &self.policy else {
            return BTreeMap::new();
        };
        read_only_vouches(&policy.state_dir).unwrap_or_else(|error| {
            warn!(%error, "could not read approved read-only vouches");
            BTreeMap::new()
        })
    }
}

fn vouch_digest(tool: &ToolKey, authority: Option<&str>) -> String {
    canonical_json_sha256(&json!({
        "tool": tool.to_string(),
        "authority": authority,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_config::PermissionsConfig;
    use caudra_storage::StateDir;
    use tempfile::TempDir;

    use super::*;

    const PLUGIN_TOOL: &str = "probe_tool";
    const SERVER: &str = "context7";
    const WHOLE_SERVER: &str = "context7.*";
    const UNDEFINED_SERVER: &str = "missing.*";
    const REVIEWED: &str = "reviewed-definition";
    const EDITED: &str = "edited-definition";

    fn manager(dir: &TempDir) -> PermissionManager {
        PermissionManager::new_persistent_in(
            PermissionsConfig {
                read_only_tools: [PLUGIN_TOOL, WHOLE_SERVER, UNDEFINED_SERVER]
                    .map(|tool| ToolKey::parse(tool).unwrap())
                    .into(),
                ..Default::default()
            },
            dir.path().to_path_buf(),
            Arc::default(),
            StateDir::from_path(dir.path().join("state")),
        )
    }

    fn defined_as(definition: &'static str) -> impl Fn(&str) -> Option<String> {
        move |server| (server == SERVER).then(|| definition.to_owned())
    }

    fn approved(manager: &PermissionManager, definition: &'static str) -> Vec<(String, bool)> {
        manager
            .read_only_vouches_with(defined_as(definition))
            .into_iter()
            .map(|vouch| (vouch.tool.to_string(), vouch.approved))
            .collect()
    }

    #[test]
    fn a_vouch_applies_once_approved_and_until_its_definition_changes() {
        let dir = TempDir::new().unwrap();
        let manager = manager(&dir);
        let vouches = manager.read_only_vouches_with(defined_as(REVIEWED));
        assert_eq!(
            vouches
                .iter()
                .map(ReadOnlyVouch::approvable)
                .collect::<Vec<_>>(),
            [true, true, false]
        );

        for vouch in &vouches {
            assert_eq!(
                manager.approve_read_only_vouch(vouch).is_ok(),
                vouch.approvable()
            );
        }

        assert_eq!(
            approved(&manager, REVIEWED),
            [
                (PLUGIN_TOOL.to_owned(), true),
                (WHOLE_SERVER.to_owned(), true),
                (UNDEFINED_SERVER.to_owned(), false),
            ]
        );
        assert_eq!(
            approved(&manager, EDITED)[1],
            (WHOLE_SERVER.to_owned(), false)
        );

        manager
            .revoke_read_only_vouch(&ToolKey::native(PLUGIN_TOOL))
            .unwrap();

        assert_eq!(
            approved(&manager, REVIEWED)[0],
            (PLUGIN_TOOL.to_owned(), false)
        );
    }

    #[test]
    fn a_manager_without_storage_vouches_for_nothing() {
        let dir = TempDir::new().unwrap();
        let manager = PermissionManager::new_nonpersistent(
            PermissionsConfig {
                read_only_tools: vec![ToolKey::native(PLUGIN_TOOL)],
                ..Default::default()
            },
            dir.path().to_path_buf(),
            Arc::default(),
        );
        let [vouch] = manager
            .read_only_vouches_with(defined_as(REVIEWED))
            .try_into()
            .unwrap();

        assert!(manager.approve_read_only_vouch(&vouch).is_err());
        assert!(!manager.vouches_read_only(&PermissionSubject::Lua {
            plugin: PLUGIN_TOOL.to_owned(),
            tool: PLUGIN_TOOL.to_owned(),
            contract: PLUGIN_TOOL.to_owned(),
        }));
    }
}
