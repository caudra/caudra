use std::path::PathBuf;
use std::slice::from_ref;

use caudra_agent::context::{ContextBuiltinState, ContextMcpStatus};
use caudra_agent::mcp::stub_session;
use caudra_agent::template::Vars;
use caudra_agent::tools::native::{self, plan};
use caudra_agent::tools::profile_policy::{
    MODE_DISABLED, PLAN_REQUIRED, PROFILE_DISABLED, PROFILE_LOADING,
};
use caudra_agent::tools::report::REASON_CONFIG;
use caudra_agent::tools::{AUTOMATION_TOOL_NAME, CODE_TOOL_NAME};
use caudra_agent::tools::{ToolEffect, ToolSource};
use caudra_agent::{AgentMode, McpPromptRef};
use caudra_config::ProfileToolExposure;
use caudra_config::ProfileToolPolicy;
use caudra_config::{Feature, FeatureFlags};
use caudra_providers::Message;
use caudra_providers::{Model, ThinkingConfig};
use caudra_workspace::PlanRef;
use serde_json::json;
use test_case::test_case;

use caudra_agent::session::turn::{model_purpose, refreshed_environment, session_tool_filter};
use caudra_agent::tools::DescriptionContext;
use caudra_providers::ModelPurpose;

use std::sync::Arc;

use caudra_agent::session::ToolsPreviewSource;
use caudra_agent::session::turn::{SessionCwd, is_automatic_input, is_peer_wake};
use caudra_agent::tools::{ToolAudience, ToolFilter, ToolRegistry};
use caudra_agent::{AgentConfig, AgentInput};

const PLAN_PATH: &str = ".caudra/plans/test.md";
const USER_MESSAGE: &str = "explicit submission";
const AUTOMATIC_REPORT: &str = "background result";
const MCP_PROMPT: &str = "test/prompt";
const PREVIEW_CWD: &str = "/preview-project";
const PREVIEW_MODEL: &str = "anthropic/claude-sonnet-4-6";
const PREVIEW_OWNER: &str = "caudra";
const PREVIEW_CONTRACT: &str = "preview-test";
const PREVIEW_MCP_TOOL: &str = "preview.lookup";
const PREVIEW_MCP_DESCRIPTION: &str = "Look up preview data";
const PREVIEW_PLAN_REF: &str = "plan-preview";
const OLD_DATE: &str = "2025-01-01";
const CURRENT_DATE: &str = "2026-10-26";
const REMOTE_PLATFORM: &str = "remote-platform";
const LOCAL_PLATFORM: &str = "local-platform";
const LOCAL_CWD: &str = "/host-project";

#[test_case(false, LOCAL_CWD, LOCAL_PLATFORM; "local_environment")]
#[test_case(true, PREVIEW_CWD, REMOTE_PLATFORM; "remote_identity_is_preserved")]
fn compaction_refreshes_date_without_replacing_remote_identity(
    remote: bool,
    cwd: &str,
    platform: &str,
) {
    let previous = Vars::new()
        .set("{cwd}", PREVIEW_CWD)
        .set("{platform}", REMOTE_PLATFORM)
        .set("{date}", OLD_DATE);
    let current = Vars::new()
        .set("{cwd}", LOCAL_CWD)
        .set("{platform}", LOCAL_PLATFORM)
        .set("{date}", CURRENT_DATE);
    let refreshed = refreshed_environment(&previous, current, SessionCwd::Follow, remote);
    assert_eq!(refreshed.apply("{cwd}"), cwd);
    assert_eq!(refreshed.apply("{platform}"), platform);
    assert_eq!(refreshed.apply("{date}"), CURRENT_DATE);
}

pub(crate) fn tools_preview_source(
    config: AgentConfig,
    policy: ProfileToolPolicy,
) -> ToolsPreviewSource {
    let registry = Arc::new(ToolRegistry::new());
    registry
        .register_audited(
            Arc::new(plan::PlanTool),
            ToolSource::Native {
                owner: PREVIEW_OWNER.into(),
                contract: PREVIEW_CONTRACT.into(),
                trusted: true,
            },
            ToolEffect::Mutating,
        )
        .unwrap();
    ToolsPreviewSource::detached(registry, config, policy)
}

#[test_case(ProfileToolExposure::Eager, ContextBuiltinState::Declared; "eager")]
#[test_case(ProfileToolExposure::Disabled, ContextBuiltinState::Disabled; "disabled")]
fn tools_preview_uses_execution_policy_and_accounting(
    exposure: ProfileToolExposure,
    expected: ContextBuiltinState,
) {
    let mut policy = ProfileToolPolicy::default();
    policy.overrides.insert(plan::NAME.into(), exposure);
    let source = tools_preview_source(AgentConfig::default(), policy);
    let model = Model::from_spec(PREVIEW_MODEL).unwrap();
    for mode in [
        AgentMode::Plan(PLAN_PATH.into()),
        AgentMode::RemotePlan(PlanRef::new(PREVIEW_PLAN_REF).unwrap()),
        AgentMode::Build,
    ] {
        let snapshot = source.snapshot(
            &model,
            &model,
            &ThinkingConfig::Off,
            &mode,
            true,
            PREVIEW_CWD,
        );
        assert_eq!(snapshot.mode, mode);
        assert_eq!(snapshot.audience, ToolAudience::MAIN);
        assert_eq!(snapshot.inventory.builtins.tools.len(), 1);
        let plan = &snapshot.inventory.builtins.tools[0];
        assert_eq!(plan.state, expected);
        assert_eq!(
            snapshot.inventory.builtins.request_tokens(),
            snapshot.usage.system_tools
        );
        assert_eq!(snapshot.usage.messages, 0);
        assert_eq!(snapshot.measured, None);
        if exposure == ProfileToolExposure::Disabled {
            assert_eq!(plan.reason, Some(PROFILE_DISABLED));
            assert_eq!(plan.tokens, 0);
        } else {
            assert!(plan.tokens > 0);
        }
    }
}

#[test_case(AgentMode::Build, false, PLAN_REQUIRED; "unbound_build")]
#[test_case(AgentMode::ReadOnly, false, PLAN_REQUIRED; "missing_target")]
#[test_case(AgentMode::Plan(PLAN_PATH.into()), true, REASON_CONFIG; "globally_disabled")]
fn tools_preview_cannot_enable_ineligible_plan(mode: AgentMode, disabled: bool, reason: &str) {
    let config = AgentConfig {
        disabled_tools: disabled
            .then(|| plan::NAME.to_owned())
            .into_iter()
            .collect(),
        ..AgentConfig::default()
    };
    let policy = serde_json::from_value(json!({"overrides":{"plan":"eager"}})).unwrap();
    let source = tools_preview_source(config, policy);
    let model = Model::from_spec(PREVIEW_MODEL).unwrap();
    let snapshot = source.snapshot(
        &model,
        &model,
        &ThinkingConfig::Off,
        &mode,
        mode.has_session_plan(None),
        PREVIEW_CWD,
    );
    assert_eq!(
        snapshot.inventory.builtins.tools[0].state,
        ContextBuiltinState::Disabled
    );
    assert_eq!(snapshot.inventory.builtins.tools[0].reason, Some(reason));
    assert_eq!(snapshot.inventory.builtins.tools[0].tokens, 0);
    assert_eq!(
        snapshot
            .inventory
            .builtins
            .count(ContextBuiltinState::Declared),
        0
    );
}

#[test_case(AgentMode::Build, ProfileToolExposure::Eager, ContextMcpStatus::Available, Some(PROFILE_LOADING); "eager")]
#[test_case(AgentMode::Build, ProfileToolExposure::Disabled, ContextMcpStatus::Disabled, Some(PROFILE_DISABLED); "profile_disables")]
#[test_case(AgentMode::ReadOnly, ProfileToolExposure::Eager, ContextMcpStatus::Disabled, Some(MODE_DISABLED); "read_only_disables_eager")]
#[test_case(AgentMode::Plan(PLAN_PATH.into()), ProfileToolExposure::Eager, ContextMcpStatus::Disabled, Some(MODE_DISABLED); "local_plan_disables_eager")]
#[test_case(AgentMode::RemotePlan(PlanRef::new(PREVIEW_PLAN_REF).unwrap()), ProfileToolExposure::Eager, ContextMcpStatus::Disabled, Some(MODE_DISABLED); "remote_plan_disables_eager")]
fn tools_preview_reports_mcp_without_declaring_it(
    mode: AgentMode,
    exposure: ProfileToolExposure,
    expected: ContextMcpStatus,
    reason: Option<&'static str>,
) {
    let session = stub_session(&[(PREVIEW_MCP_TOOL, PREVIEW_MCP_DESCRIPTION)]);
    let before = session.tool_inventory();
    let mut policy = ProfileToolPolicy::default();
    policy
        .overrides
        .insert(plan::NAME.into(), ProfileToolExposure::Disabled);
    policy.overrides.insert(PREVIEW_MCP_TOOL.into(), exposure);
    let mut source = tools_preview_source(AgentConfig::default(), policy);
    source.mcp = Some(session);
    let model = Model::from_spec(PREVIEW_MODEL).unwrap();
    let snapshot = source.snapshot(
        &model,
        &model,
        &ThinkingConfig::Off,
        &mode,
        mode.has_session_plan(None),
        PREVIEW_CWD,
    );
    assert_eq!(snapshot.inventory.mcp.tools.len(), 1);
    let tool = &snapshot.inventory.mcp.tools[0];
    assert_eq!(tool.qualified_name, PREVIEW_MCP_TOOL);
    assert_eq!((tool.status, tool.reason), (expected, reason));
    assert_eq!(snapshot.usage.mcp_tools, 0);
    assert_eq!(source.mcp.as_ref().unwrap().tool_inventory(), before);
}

#[test_case("", false, false, None, true, true; "peer_wake")]
#[test_case("", false, false, Some(Message::observation(AUTOMATIC_REPORT.into())), true, false; "automatic_report")]
#[test_case("", false, false, Some(Message::synthetic(AUTOMATIC_REPORT.into())), true, false; "goal_checkin")]
#[test_case(USER_MESSAGE, false, false, None, false, false; "explicit_message")]
#[test_case("", true, false, None, false, false; "explicit_resume")]
#[test_case("", false, true, None, false, false; "explicit_mcp_prompt")]
fn only_automatic_input_uses_committed_route(
    message: &str,
    resume: bool,
    prompt: bool,
    preamble: Option<Message>,
    automatic: bool,
    peer_wake: bool,
) {
    let input = || AgentInput {
        message: message.into(),
        mode: AgentMode::Build,
        plan: None,
        images: Vec::new(),
        documents: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        preamble: preamble.clone().into_iter().collect(),
        thinking: Default::default(),
        fast: false,
        prompt: prompt.then(|| {
            Box::new(McpPromptRef {
                qualified_name: MCP_PROMPT.into(),
                arguments: Default::default(),
            })
        }),
        resume,
        message_id: None,
    };
    assert_eq!(is_automatic_input(&input()), automatic);
    assert_eq!(is_peer_wake(from_ref(&input())), peer_wake);
    assert_eq!(is_peer_wake(&[input(), input()]), peer_wake);
    let mut local_input = input();
    local_input.message = USER_MESSAGE.into();
    assert!(!is_peer_wake(&[input(), local_input]));
}

#[test]
fn empty_input_batch_is_not_a_peer_wake() {
    assert!(!is_peer_wake(&[]));
}

#[test_case(AgentMode::Build, ModelPurpose::Chat ; "build_uses_chat")]
#[test_case(AgentMode::ReadOnly, ModelPurpose::Chat ; "read_only_uses_chat")]
#[test_case(AgentMode::Plan(PathBuf::from(PLAN_PATH)), ModelPurpose::Plan ; "plan_uses_plan")]
fn input_mode_selects_model_purpose(mode: AgentMode, purpose: ModelPurpose) {
    assert_eq!(model_purpose(&mode), purpose);
}

#[test]
fn a_code_hosted_tool_stays_callable_without_a_declaration() {
    let registry = ToolRegistry::new();
    native::register(&registry, FeatureFlags::NONE.with(Feature::Automations)).unwrap();
    let definitions = registry.definitions_split(
        &Vars::new(),
        &DescriptionContext {
            filter: &ToolFilter::All,
            audience: ToolAudience::MAIN,
            workflows_available: false,
        },
        false,
    );
    let filter = session_tool_filter(
        &definitions.declared,
        &definitions.hosted,
        &AgentMode::Build,
    );

    assert!(
        !definitions
            .declared
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == AUTOMATION_TOOL_NAME)
    );
    assert!(filter.matches(CODE_TOOL_NAME));
    assert!(filter.matches(AUTOMATION_TOOL_NAME));
}
