//! What a turn inside a computer is held to of the limits of the computer's space.
//!
//! The hub answers the model requests, so it holds the turn to the models, accounts and budgets
//! of the space itself. The guest runs the calls, so the limits on those travel with the turn.
//! Before each call the guest asks the hub whether they still hold.

use std::collections::BTreeSet;
use std::time::Duration;

use caudra_config::limits::{Level, LevelOwner, LimitPart, MCP_TOOL_PREFIX, Refusal};
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::spaces::limits::{BlockedCall, ItemSet, Limits};
use flume::Sender;
use serde::{Deserialize, Serialize};

use super::COMPUTER_TOOL_NAMES;
use crate::cancel::CancelToken;
use crate::permissions::{GuardCall, GuardDenial, ToolGuard};
use crate::tools::BoxFuture;

/// What every tool of a session inside a computer counts as.
const COMPUTER_CALL: &str = "computer:exec";
/// The characters that end the fixed start of a pattern.
const WILDCARDS: [char; 5] = ['*', '?', '[', '{', '\\'];
const HUB_TIMEOUT: Duration = Duration::from_secs(60);
const STOPPED: &str = "the hub stopped the turn before this call ran";

/// One level of a space's limits, as far as the guest holds its calls to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestLevel {
    owner: LevelOwner,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tools: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp_servers: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blocked: Vec<BlockedCall>,
}

impl GuestLevel {
    /// `None` when `level` limits nothing the guest runs.
    fn new(level: &Level) -> Option<Self> {
        let limits = level.limits();
        let tools = limits.tools.as_ref().and_then(server_tools);
        let limited = tools.is_some() || limits.mcp_servers.is_some() || !limits.blocked.is_empty();
        limited.then(|| Self {
            owner: level.owner().clone(),
            tools,
            mcp_servers: limits.mcp_servers.clone(),
            blocked: limits.blocked.clone(),
        })
    }

    /// `space` with this level added.
    pub(super) fn hold(self, space: &SpaceContext) -> Result<SpaceContext, Refusal> {
        let limits = Limits {
            tools: self.tools,
            mcp_servers: self.mcp_servers,
            blocked: self.blocked,
            ..Limits::default()
        };
        space.with_level(self.owner, limits)
    }

    /// What the level limits, whoever set it.
    fn limited(&self) -> (&Option<ItemSet>, &Option<ItemSet>, &[BlockedCall]) {
        (&self.tools, &self.mcp_servers, &self.blocked)
    }
}

/// What `tools` says about the tools of MCP servers. The computer's own tools count as
/// [`COMPUTER_CALL`], so their names mean nothing here. Only a pattern that starts with a
/// wildcard other than a single `*` may still take some of them away.
fn server_tools(tools: &ItemSet) -> Option<ItemSet> {
    let of_a_server = |name: &String| {
        let start = name.split(WILDCARDS).next().unwrap_or_default();
        start.starts_with(MCP_TOOL_PREFIX) || MCP_TOOL_PREFIX.starts_with(start)
    };
    let names = tools.items().iter().flat_map(|name| with_a_start(name));
    let mut named: BTreeSet<_> = names.filter(of_a_server).collect();
    match tools {
        ItemSet::Only(_) => {
            named.extend(COMPUTER_TOOL_NAMES.iter().map(|name| (*name).to_owned()));
            Some(ItemSet::Only(named))
        }
        ItemSet::Except(_) => (!named.is_empty()).then_some(ItemSet::Except(named)),
    }
}

/// `name`. One that starts with `*` becomes two patterns, which together match the same tools of
/// MCP servers: one for a `*` that stands for nothing, and one for a `*` that stands for a text,
/// which has to start with the first letter of their names. No tool of the computer does.
fn with_a_start(name: &str) -> Vec<String> {
    match name.strip_prefix('*') {
        Some(rest) if !rest.is_empty() && !rest.starts_with('*') => {
            vec![rest.to_owned(), format!("{}{name}", &MCP_TOOL_PREFIX[..1])]
        }
        _ => vec![name.to_owned()],
    }
}

/// The levels of `space` that travel with a turn in one of its computers, or why no turn may run
/// there.
pub fn for_guest(space: &SpaceView) -> Result<Vec<GuestLevel>, Refusal> {
    space.check_running()?;
    let limits = space.limits();
    limits.check(LimitPart::Tool, COMPUTER_CALL)?;
    let levels = limits.levels().iter();
    Ok(levels.filter_map(|level| GuestLevel::new(level)).collect())
}

/// Whether `known` and `now` hold a guest to the same, whatever the spaces that limit it are called.
pub fn same_limits(known: &[GuestLevel], now: &[GuestLevel]) -> bool {
    let now = now.iter().map(GuestLevel::limited);
    known.iter().map(GuestLevel::limited).eq(now)
}

/// A guest's question whether the turn's limits still hold. The hub answers it through this, or
/// stops the turn.
pub type Check = Sender<()>;

/// Holds each call back until the hub answered its [`Check`].
pub(super) struct HubGuard {
    pub checks: Sender<Check>,
    pub cancel: CancelToken,
}

impl ToolGuard for HubGuard {
    fn is_active(&self) -> bool {
        true
    }

    fn timeout(&self) -> Duration {
        HUB_TIMEOUT
    }

    fn check(&self, _: GuardCall) -> BoxFuture<'static, Result<(), GuardDenial>> {
        let (check, checked) = flume::bounded(1);
        let _ = self.checks.send(check);
        let cancel = self.cancel.clone();
        Box::pin(async move {
            match cancel.race(checked.recv_async()).await {
                Ok(Ok(())) => Ok(()),
                _ => Err(GuardDenial {
                    plugin: None,
                    reason: STOPPED.to_owned(),
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;

    const SPACE: &str = "Release";
    const SERVER_TOOL: &str = "mcp:github.close";

    fn sent(limits: Value) -> Result<Vec<GuestLevel>, Refusal> {
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached().with_limits(SPACE, limits).unwrap();
        for_guest(&space.held())
    }

    #[test_case(json!({"except": ["file_write", "shell"]}), "shell", true; "own_tool_the_space_blocks")]
    #[test_case(json!({"only": ["computer"]}), "shell", true; "own_tool_a_list_leaves_out")]
    #[test_case(json!({"only": ["computer"]}), SERVER_TOOL, false; "list_without_servers")]
    #[test_case(json!({"only": ["computer", "mcp:github"]}), SERVER_TOOL, true; "list_with_the_server")]
    #[test_case(json!({"only": ["computer", "mcp:docs"]}), SERVER_TOOL, false; "list_with_another_server")]
    #[test_case(json!({"except": [SERVER_TOOL, "shell"]}), SERVER_TOOL, false; "blocked_server_tool")]
    #[test_case(json!({"except": [SERVER_TOOL, "shell"]}), "mcp:github.open", true; "another_tool_of_the_server")]
    #[test_case(json!({"except": ["mcp"]}), SERVER_TOOL, false; "every_server_blocked")]
    #[test_case(json!({"except": ["*.close"]}), SERVER_TOOL, false; "blocked_by_a_pattern")]
    #[test_case(json!({"except": ["*:github*"]}), SERVER_TOOL, false; "blocked_by_a_pattern_within_the_prefix")]
    #[test_case(json!({"except": ["*mcp:github*"]}), SERVER_TOOL, false; "blocked_by_a_pattern_before_the_prefix")]
    #[test_case(json!({"except": ["*write"]}), "mcp:files.write", false; "server_tool_a_pattern_ends_like")]
    #[test_case(json!({"except": ["*write"]}), "file_write", true; "own_tool_a_pattern_ends_like")]
    fn a_guest_judges_only_the_tools_of_servers_by_name(tools: Value, tool: &str, allowed: bool) {
        let space = sent(json!({ "tools": tools }))
            .unwrap()
            .into_iter()
            .try_fold(SpaceContext::detached(), |space, level| level.hold(&space))
            .unwrap();
        assert_eq!(space.check(LimitPart::Tool, tool).is_ok(), allowed);
    }

    #[test_case(json!({"except": ["computer"]}); "blocked")]
    #[test_case(json!({"only": ["shell", "file_write"]}); "left_out_of_a_list")]
    fn no_turn_runs_where_the_space_blocks_computers(tools: Value) {
        let refusal = sent(json!({ "tools": tools })).unwrap_err();
        assert!(matches!(refusal, Refusal::Blocked(blocked) if blocked.item == COMPUTER_CALL));
    }

    #[test]
    fn what_the_hub_checks_itself_does_not_travel() {
        let limits = json!({
            "tools": {"except": ["shell"]},
            "websites": {"only": ["example.com"]},
            "effort": "low",
            "budget": {"usd": 1.0, "per": "day"},
            "changes_only_in_projects": true,
        });
        assert_eq!(sent(limits), Ok(Vec::new()));
    }
}
