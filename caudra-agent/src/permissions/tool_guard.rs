use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures_lite::future;
use serde_json::Value;
use tracing::warn;

use super::PermissionManager;
use crate::session::prompt_submit::PromptSubmitHook;
use crate::tools::ToolContext;
use crate::tools::registry::BoxFuture;

/// How long a call waits for the plugins' tool guards before it is denied.
pub const TOOL_GUARD_TIMEOUT: Duration = Duration::from_secs(2);
pub const TOOL_GUARD_DENIED_PREFIX: &str = "Denied by plugin";
const GUARDS_TIMED_OUT: &str = "the tool guards did not answer in time";
const INCOGNITO_GUARD: &str = "incognito chats cannot send tool inputs to plugin guards";
const GUARDS_LABEL: &str = "tool guards";

/// One tool call as a plugin's tool guard sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardCall {
    /// The registered tool's name, or `<module>:<call>` for a module call from `code`, such
    /// as `mcp:github.create_issue` or `history:search`.
    pub tool: String,
    pub input: Value,
    /// The session's model as `provider/model`.
    pub model: String,
    /// `main`, `research_sub` or `general_sub`.
    pub audience: Option<&'static str>,
    /// `build`, `read_only` or `plan`.
    pub mode: &'static str,
    pub session_id: Option<String>,
    /// The call as a `code` snippet wrote it, for a tool the snippet called.
    pub called_as: Option<String>,
}

/// Why a guard refused a call. A guard that failed or never answered refuses too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardDenial {
    pub plugin: Option<Arc<str>>,
    pub reason: String,
}

impl fmt::Display for GuardDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let by = self.plugin.as_deref().unwrap_or(GUARDS_LABEL);
        write!(f, "{TOOL_GUARD_DENIED_PREFIX} {by}: {}", self.reason)
    }
}

/// What plugins hold every tool call to before any permission rule applies, such as
/// `caudra.api.register_tool_guard`.
pub trait ToolGuard: Send + Sync {
    /// Whether any guard is registered, so a call skips the round trip when none is.
    fn is_active(&self) -> bool;

    /// How long a call waits for [`Self::check`] before it is denied.
    fn timeout(&self) -> Duration {
        TOOL_GUARD_TIMEOUT
    }

    /// Passes `call`, or says why not. A guard that fails must deny.
    fn check(&self, call: GuardCall) -> BoxFuture<'static, Result<(), GuardDenial>>;
}

impl PermissionManager {
    pub(crate) fn set_tool_guard(&self, guard: Arc<dyn ToolGuard>) {
        self.plugin_rules.set_guard(guard);
    }

    pub(crate) fn tool_guard(&self) -> Option<Arc<dyn ToolGuard>> {
        self.plugin_rules.guard().filter(|guard| guard.is_active())
    }

    pub(crate) fn prompt_submit_hook(&self) -> Option<Arc<dyn PromptSubmitHook>> {
        self.plugin_rules
            .prompt_submit()
            .filter(|hook| hook.is_active())
    }
}

/// Holds a call to the plugins' tool guards, denying it when they do not answer within
/// [`ToolGuard::timeout`]. `tool` is only named when a guard is registered.
pub(crate) async fn guard_tool_call(
    ctx: &ToolContext,
    tool: impl FnOnce() -> String,
    input: &Value,
) -> Result<(), GuardDenial> {
    let Some(guard) = ctx.permissions.tool_guard() else {
        return Ok(());
    };
    if ctx.is_incognito() {
        return Err(GuardDenial {
            plugin: None,
            reason: INCOGNITO_GUARD.into(),
        });
    }
    let call = GuardCall {
        tool: tool(),
        input: input.clone(),
        model: ctx.model.spec(),
        audience: ctx.audience.name(),
        mode: ctx.mode.name(),
        session_id: ctx
            .session_id
            .as_ref()
            .map(|session| session.as_str().to_owned()),
        called_as: ctx.hosted.as_ref().map(|hosted| hosted.called_as.clone()),
    };
    let tool = call.tool.clone();
    let timeout = guard.timeout();
    let verdict = future::or(guard.check(call), async {
        smol::Timer::after(timeout).await;
        Err(GuardDenial {
            plugin: None,
            reason: GUARDS_TIMED_OUT.to_owned(),
        })
    })
    .await;
    if let Err(denial) = &verdict {
        warn!(
            tool = %tool,
            plugin = denial.plugin.as_deref(),
            reason = %denial.reason,
            "tool guard denied a call"
        );
    }
    verdict
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::Mutex;

    use caudra_config::DefaultEffect;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::tools::test_support::{guarded_permissions, stub_ctx_with_permissions};

    #[test_case(true; "inactive_guard_does_not_block_reads")]
    #[test_case(false; "active_guard_blocks_without_receiving_input")]
    fn incognito_keeps_calls_out_of_plugins(inactive: bool) {
        let guard = Arc::new(RecordingGuard {
            inactive,
            ..Default::default()
        });
        let permissions = guarded_permissions(guard.clone(), DefaultEffect::Allow);
        let mut ctx = stub_ctx_with_permissions(&AgentMode::ReadOnly, permissions);
        ctx.opts.purpose = Some(LedgerPurpose::Incognito.storage_name());
        let result = smol::block_on(guard_tool_call(&ctx, || "file_read".into(), &Value::Null));
        assert_eq!(
            result.err().map(|error| error.reason),
            (!inactive).then(|| INCOGNITO_GUARD.into())
        );
        assert!(guard.calls().is_empty());
    }

    /// Records every call it is asked about and answers each with `denial`.
    #[derive(Default)]
    pub(crate) struct RecordingGuard {
        pub(crate) inactive: bool,
        pub(crate) denial: Option<GuardDenial>,
        pub(crate) calls: Mutex<Vec<GuardCall>>,
    }

    impl RecordingGuard {
        pub(crate) fn denying(plugin: &str, reason: &str) -> Self {
            Self {
                denial: Some(GuardDenial {
                    plugin: Some(plugin.into()),
                    reason: reason.to_owned(),
                }),
                ..Self::default()
            }
        }

        pub(crate) fn calls(&self) -> Vec<GuardCall> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ToolGuard for RecordingGuard {
        fn is_active(&self) -> bool {
            !self.inactive
        }

        fn check(&self, call: GuardCall) -> BoxFuture<'static, Result<(), GuardDenial>> {
            self.calls.lock().unwrap().push(call);
            let verdict = self.denial.clone().map_or(Ok(()), Err);
            Box::pin(future::ready(verdict))
        }
    }
}
