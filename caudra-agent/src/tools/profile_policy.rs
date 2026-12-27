use caudra_config::limits::LimitPart;
use caudra_config::spaces::SpaceView;
use caudra_config::{CODE_HOSTED_TOOLS, ProfileToolExposure, ProfileToolPolicy, ProfileToolSource};
use serde_json::Value;

use super::{
    CODE_TOOL_NAME, DescriptionContext, LocalToolEntry, LocalTools, RegisteredTool,
    TOOL_OUTPUT_TOOL_NAME, ToolContext, ToolDefinitions, ToolFilter, ToolRegistry, ToolSource,
};

pub const PROFILE_DISABLED: &str = "disabled by the selected profile";
pub const CEILING_DISABLED: &str = "excluded by the availability ceiling";
pub const MODE_DISABLED: &str = "unavailable in the executing mode or audience";
pub const REQUIRED_INFRASTRUCTURE: &str = "required host infrastructure";
pub const PROFILE_LOADING: &str = "selected profile loading policy";
pub const LEGACY_LOADING: &str = "legacy loading policy";
pub const PLAN_TOOL_NAME: &str = "plan";
pub const PLAN_REQUIRED: &str = "requires a session plan";
pub const SPACE_BLOCKED: &str = "blocked by the limits of its space";
/// Native tools no filter or profile withholds: the pager for oversized results, and `code`,
/// which hosts the modules that replaced tools of their own.
const REQUIRED_TOOLS: &[&str] = &[TOOL_OUTPUT_TOOL_NAME, CODE_TOOL_NAME];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolExposureDecision {
    pub exposure: ProfileToolExposure,
    pub reason: &'static str,
}

impl ToolExposureDecision {
    pub fn available(&self) -> bool {
        self.exposure != ProfileToolExposure::Disabled
    }
}

pub fn source_kind(source: &ToolSource) -> ProfileToolSource {
    match source {
        ToolSource::Native { trusted: true, .. } => ProfileToolSource::Native,
        ToolSource::Mcp { .. } => ProfileToolSource::Mcp,
        _ => ProfileToolSource::Custom,
    }
}

/// `session_plan` says whether the actor has a session plan: its planning
/// target, its binding, or the one a task inherited.
pub fn registered_decision(
    entry: &RegisteredTool,
    ctx: &DescriptionContext,
    profile: &ProfileToolPolicy,
    session_plan: bool,
) -> ToolExposureDecision {
    let source = source_kind(&entry.source);
    if source == ProfileToolSource::Native && entry.name() == PLAN_TOOL_NAME && !session_plan {
        return disabled(PLAN_REQUIRED);
    }
    if !entry.tool.audience().contains(ctx.audience)
        || (ctx.policy().is_read_only()
            && !entry.is_visible_in_read_only()
            && !ctx
                .permissions
                .is_some_and(|permissions| entry.vouched_read_only(permissions)))
    {
        return disabled(MODE_DISABLED);
    }
    if source == ProfileToolSource::Native && REQUIRED_TOOLS.contains(&entry.name()) {
        return ToolExposureDecision {
            exposure: ProfileToolExposure::Eager,
            reason: REQUIRED_INFRASTRUCTURE,
        };
    }
    // Limits name the module calls a hosted tool answers, never the tool.
    if !CODE_HOSTED_TOOLS.contains(&entry.name()) && !space_allows(ctx.space, entry.name()) {
        return disabled(SPACE_BLOCKED);
    }
    if !ctx.filter.matches(entry.name()) {
        return disabled(CEILING_DISABLED);
    }
    exposure_decision(profile, entry.name(), source)
}

fn space_allows(space: Option<&SpaceView>, name: &str) -> bool {
    space.is_none_or(|space| space.limits().allows(LimitPart::Tool, name))
}

pub fn local_decision(
    name: &str,
    entry: &LocalToolEntry,
    filter: &ToolFilter,
    profile: &ProfileToolPolicy,
    space: Option<&SpaceView>,
) -> ToolExposureDecision {
    if filter.is_read_only() && !entry.effect.is_safe_in_read_only() {
        return disabled(MODE_DISABLED);
    }
    if entry.is_required() {
        return ToolExposureDecision {
            exposure: ProfileToolExposure::Eager,
            reason: REQUIRED_INFRASTRUCTURE,
        };
    }
    if !space_allows(space, name) {
        return disabled(SPACE_BLOCKED);
    }
    if !filter.matches(name) {
        return disabled(CEILING_DISABLED);
    }
    exposure_decision(profile, name, ProfileToolSource::Custom)
}

fn exposure_decision(
    profile: &ProfileToolPolicy,
    name: &str,
    source: ProfileToolSource,
) -> ToolExposureDecision {
    match profile.exposure(name, source) {
        Some(ProfileToolExposure::Disabled) => disabled(PROFILE_DISABLED),
        Some(exposure) => ToolExposureDecision {
            exposure,
            reason: PROFILE_LOADING,
        },
        None => ToolExposureDecision {
            exposure: ProfileToolExposure::Eager,
            reason: LEGACY_LOADING,
        },
    }
}

fn disabled(reason: &'static str) -> ToolExposureDecision {
    ToolExposureDecision {
        exposure: ProfileToolExposure::Disabled,
        reason,
    }
}

pub fn append_local_definitions(
    definitions: &mut ToolDefinitions,
    locals: impl IntoIterator<Item = Value>,
    bindings: &LocalTools,
    filter: &ToolFilter,
    profile: &ProfileToolPolicy,
    space: Option<&SpaceView>,
) {
    for definition in locals {
        let Some(name) = definition["name"].as_str() else {
            continue;
        };
        let Some(entry) = bindings.get(name) else {
            continue;
        };
        if local_decision(name, entry, filter, profile, space).available()
            && let Some(declared) = definitions.declared.as_array_mut()
        {
            declared.push(definition);
        }
    }
}

pub fn configure_definitions(definitions: &mut ToolDefinitions, ctx: &ToolContext) {
    let filter = ctx
        .tool_filter
        .clone()
        .intersect(&ctx.tool_ceiling)
        .for_mode(&ctx.mode);
    let declared = definitions
        .declared
        .take()
        .as_array()
        .cloned()
        .unwrap_or_default();
    let session_plan = ctx.has_session_plan();
    let space = ctx.space.shown();
    let mut eager = Vec::new();
    for definition in declared {
        let Some(name) = definition["name"].as_str() else {
            continue;
        };
        let decision = if let Some(local) = ctx.local_tools.get(name) {
            local_decision(name, local, &filter, &ctx.profile_tool_policy, Some(&space))
        } else if let Some(entry) = ctx.registry.get(name) {
            if !ctx.tool_available(name) {
                continue;
            }
            registered_decision(
                &entry,
                &DescriptionContext {
                    filter: &filter,
                    audience: ctx.audience,
                    permissions: Some(&ctx.permissions),
                    space: Some(&space),
                },
                &ctx.profile_tool_policy,
                session_plan,
            )
        } else {
            exposure_decision(&ctx.profile_tool_policy, name, ProfileToolSource::Custom)
        };
        if decision.available() {
            eager.push(definition);
        }
    }
    definitions.declared = Value::Array(eager);
    super::execution::configure_declared(
        &mut definitions.declared,
        &ctx.config,
        ctx.background.is_some(),
        ctx.job_scope().is_some(),
    );
}

impl ToolContext {
    pub fn tool_available(&self, name: &str) -> bool {
        tool_available(&self.registry, self, name)
    }
}

pub fn tool_available(registry: &ToolRegistry, ctx: &ToolContext, name: &str) -> bool {
    let name = ctx.resolve_tool_name_alias(name);
    let filter = ctx
        .tool_filter
        .clone()
        .intersect(&ctx.tool_ceiling)
        .for_mode(&ctx.mode);
    let space = ctx.space.held();
    if let Some(local) = ctx.local_tools.get(name) {
        return local_decision(name, local, &filter, &ctx.profile_tool_policy, Some(&space))
            .available();
    }
    if let Some(entry) = registry.get(name) {
        return registered_decision(
            &entry,
            &DescriptionContext {
                filter: &filter,
                audience: ctx.audience,
                permissions: Some(&ctx.permissions),
                space: Some(&space),
            },
            &ctx.profile_tool_policy,
            ctx.has_session_plan(),
        )
        .available();
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::tools::native::plan::PlanTarget;
    use crate::tools::{
        DescriptionContext, ToolAudience, ToolDefinitions, ToolEffect, ToolFilter, ToolRegistry,
        ToolSource, audited_local_tool,
        registry::{ParseError, Tool, ToolInvocation},
        test_support::{NamedMock, stub_ctx},
    };
    use crate::{
        AgentMode,
        agent::tool_dispatch::{self, Emit},
        template::Vars,
    };
    use caudra_config::ProfileToolPolicy;
    use caudra_config::limits::LimitPart;
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::tool_ledger::ToolOutcome;
    use serde_json::{Value, json};
    use std::{
        borrow::Cow,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use test_case::test_case;

    const CUSTOM: &str = "custom_reader";
    const READ: &str = "file_read";
    const WRITE: &str = "file_write";
    const PAGER: &str = "tool_output";
    const CODE: &str = "code";
    const CALL: &str = "profile-call";
    const OK: &str = "completed";
    const PLAN_PATH: &str = "plan.md";
    const LEVEL: &str = "scout";

    struct CountedTool(Arc<AtomicUsize>);

    impl Tool for CountedTool {
        fn name(&self) -> &str {
            CUSTOM
        }
        fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
            CUSTOM.into()
        }
        fn schema(&self) -> Value {
            json!({"type":"object"})
        }
        fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            NamedMock::new(CUSTOM, ToolAudience::all()).parse(input)
        }
    }

    fn profile(value: Value) -> Arc<ProfileToolPolicy> {
        Arc::new(serde_json::from_value(value).unwrap())
    }

    fn registry() -> Arc<ToolRegistry> {
        let registry = Arc::new(ToolRegistry::new());
        for (name, effect) in [
            (CUSTOM, ToolEffect::ReadOnly),
            (READ, ToolEffect::ReadOnly),
            (WRITE, ToolEffect::Mutating),
            (PAGER, ToolEffect::ReadOnly),
            (CODE, ToolEffect::ReadOnly),
        ] {
            registry
                .register_audited(
                    Arc::new(NamedMock::new(name, ToolAudience::all())),
                    NamedMock::source(),
                    effect,
                )
                .unwrap();
        }
        registry
    }

    #[test_case(ToolFilter::All, json!({"default":"disabled"}); "profile_default_disabled")]
    #[test_case(ToolFilter::Only(Vec::new()), json!({}); "empty_allow_list")]
    #[test_case(ToolFilter::AllExcept(vec![CODE.into(), READ.into()]), json!({}); "disabled_list")]
    fn code_is_declared_whatever_the_filters_say(filter: ToolFilter, policy: Value) {
        let registry = registry();
        let split = registry.definitions_split_with_policy(
            &Vars::new(),
            &DescriptionContext {
                filter: &filter,
                audience: ToolAudience::MAIN,
                permissions: None,
                space: None,
            },
            false,
            &profile(policy),
            false,
        );
        assert!(split.available_filter().matches(CODE));
        assert!(!split.available_filter().matches(READ));
    }

    fn held_to(limits: Value) -> SpaceContext {
        SpaceContext::detached()
            .with_limits(LEVEL, serde_json::from_value(limits).unwrap())
            .unwrap()
    }

    /// The pager and `code` stay: every call they carry is held to the space itself.
    #[test_case(json!({"tools":{"except":[CUSTOM]}}), &[READ, WRITE, PAGER, CODE]; "one_tool_blocked")]
    #[test_case(json!({"tools":{"only":[READ]}}), &[READ, PAGER, CODE]; "one_tool_allowed")]
    fn a_space_decides_which_tools_are_offered(limits: Value, offered: &[&str]) {
        let split = registry().definitions_split_with_policy(
            &Vars::new(),
            &DescriptionContext {
                filter: &ToolFilter::All,
                audience: ToolAudience::MAIN,
                permissions: None,
                space: Some(&held_to(limits).shown()),
            },
            false,
            &profile(json!({})),
            false,
        );
        let available = split.available_filter();
        let shown: Vec<&str> = [CUSTOM, READ, WRITE, PAGER, CODE]
            .into_iter()
            .filter(|name| available.matches(name))
            .collect();
        assert_eq!(shown, offered);
    }

    #[test_case(false; "registered")]
    #[test_case(true; "local")]
    fn a_tool_its_space_blocks_never_runs(local: bool) {
        smol::block_on(async {
            let mut ctx = stub_ctx(&AgentMode::Build);
            let calls = Arc::new(AtomicUsize::new(0));
            if local {
                let called = Arc::clone(&calls);
                let entry = audited_local_tool(ToolEffect::ReadOnly, move |_, _| {
                    called.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async { Ok(OK.into()) })
                });
                ctx.local_tools = Arc::new([(CUSTOM.into(), entry)].into());
            } else {
                ctx.registry
                    .register_audited(
                        Arc::new(CountedTool(Arc::clone(&calls))),
                        NamedMock::source(),
                        ToolEffect::ReadOnly,
                    )
                    .unwrap();
            }
            ctx.space = held_to(json!({"tools":{"except":[CUSTOM]}}));
            let done = tool_dispatch::run(
                &ctx.registry,
                None,
                CALL.into(),
                CUSTOM,
                &json!({}),
                &ctx,
                Emit::Silent,
            )
            .await;
            let refusal = ctx.space.check(LimitPart::Tool, CUSTOM).unwrap_err();
            assert_eq!(done.accounting.outcome, Some(ToolOutcome::Denied));
            assert_eq!(done.output.as_text(), refusal.to_string());
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        });
    }

    /// `bound` is the session binding a main agent carries or a task inherits.
    #[test_case(true, AgentMode::Plan(PLAN_PATH.into()), false, ToolAudience::MAIN, true; "main_plan")]
    #[test_case(true, AgentMode::Build, true, ToolAudience::MAIN, true; "main_build_with_binding")]
    #[test_case(true, AgentMode::Build, false, ToolAudience::MAIN, false; "main_build_without_binding")]
    #[test_case(true, AgentMode::ReadOnly, true, ToolAudience::RESEARCH_SUB, true; "task_with_inherited_plan")]
    #[test_case(true, AgentMode::ReadOnly, false, ToolAudience::RESEARCH_SUB, false; "task_without_plan")]
    #[test_case(false, AgentMode::Build, false, ToolAudience::MAIN, true; "custom_plan_needs_no_session_plan")]
    fn plan_exposure_follows_the_session_plan(
        native: bool,
        mode: AgentMode,
        bound: bool,
        audience: ToolAudience,
        available: bool,
    ) {
        let mut ctx = stub_ctx(&mode);
        ctx.audience = audience;
        ctx.plan = bound.then(|| PlanTarget::Local(PLAN_PATH.into()));
        let source = if native {
            NamedMock::source()
        } else {
            ToolSource::Lua {
                plugin: CUSTOM.into(),
                contract: CUSTOM.into(),
                bundled: false,
            }
        };
        ctx.registry
            .register_audited(
                Arc::new(NamedMock::new(super::PLAN_TOOL_NAME, ToolAudience::all())),
                source,
                ToolEffect::ReadOnly,
            )
            .unwrap();
        ctx.profile_tool_policy = profile(json!({"default":"eager"}));
        let mut definitions = ToolDefinitions {
            declared: json!([{"name":super::PLAN_TOOL_NAME,"input_schema":{"type":"object"}}]),
            hosted: Vec::new(),
        };
        super::configure_definitions(&mut definitions, &ctx);

        assert_eq!(ctx.tool_available(super::PLAN_TOOL_NAME), available);
        assert_eq!(
            definitions
                .available_filter()
                .matches(super::PLAN_TOOL_NAME),
            available
        );
    }

    #[test_case("graph"; "graph_without_experiments")]
    #[test_case("shell"; "shell_without_scope")]
    fn eager_profile_exposes_registered_tools(name: &'static str) {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.registry
            .register_audited(
                Arc::new(NamedMock::new(name, ToolAudience::all())),
                NamedMock::source(),
                ToolEffect::ReadOnly,
            )
            .unwrap();
        ctx.profile_tool_policy = profile(json!({"default":"eager"}));
        assert!(ctx.tool_available(name));
    }

    #[test_case(false; "native")]
    #[test_case(true; "plugin")]
    fn disabled_registered_binding_never_parses(plugin: bool) {
        smol::block_on(async {
            let mut ctx = stub_ctx(&AgentMode::Build);
            let calls = Arc::new(AtomicUsize::new(0));
            let source = if plugin {
                ToolSource::Lua {
                    plugin: CUSTOM.into(),
                    contract: CUSTOM.into(),
                    bundled: false,
                }
            } else {
                NamedMock::source()
            };
            ctx.registry
                .register_audited(
                    Arc::new(CountedTool(Arc::clone(&calls))),
                    source,
                    ToolEffect::ReadOnly,
                )
                .unwrap();
            ctx.profile_tool_policy = profile(json!({"default":"disabled"}));
            let done = tool_dispatch::run(
                &ctx.registry,
                None,
                CALL.into(),
                CUSTOM,
                &json!({}),
                &ctx,
                Emit::Silent,
            )
            .await;
            assert_eq!(done.accounting.outcome, Some(ToolOutcome::Denied));
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        });
    }

    #[test_case(false; "ordinary_shadow")]
    #[test_case(true; "host_required_sink")]
    fn only_host_bound_local_sinks_are_required(required: bool) {
        smol::block_on(async {
            let mut ctx = stub_ctx(&AgentMode::ReadOnly);
            let calls = Arc::new(AtomicUsize::new(0));
            let called = Arc::clone(&calls);
            let entry = audited_local_tool(ToolEffect::ReadOnly, move |_, _| {
                called.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(OK.into()) })
            });
            let entry = if required {
                entry.required_output()
            } else {
                entry
            };
            ctx.local_tools = Arc::new([(PAGER.into(), entry)].into());
            ctx.tool_filter = ToolFilter::Only(Vec::new());
            ctx.profile_tool_policy = profile(json!({"default":"disabled"}));
            let done = tool_dispatch::run(
                &ctx.registry,
                None,
                CALL.into(),
                PAGER,
                &json!({}),
                &ctx,
                Emit::Silent,
            )
            .await;
            assert_eq!(done.is_error, !required);
            assert_eq!(calls.load(Ordering::SeqCst), usize::from(required));
        });
    }

    #[test_case(false; "local_schema_available")]
    #[test_case(true; "local_schema_ceiling")]
    fn local_definitions_obey_the_same_ceiling_as_dispatch(blocked: bool) {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.local_tools = Arc::new(
            [(
                CUSTOM.into(),
                audited_local_tool(ToolEffect::ReadOnly, |_, _| {
                    Box::pin(async { Ok(OK.into()) })
                }),
            )]
            .into(),
        );
        ctx.profile_tool_policy = profile(json!({"default":"eager"}));
        if blocked {
            ctx.tool_ceiling = ToolFilter::Only(Vec::new());
        }
        let mut definitions = ToolDefinitions {
            declared: json!([{"name":CUSTOM,"input_schema":{"type":"object"}}]),
            hosted: Vec::new(),
        };
        super::configure_definitions(&mut definitions, &ctx);
        assert_eq!(definitions.available_filter().matches(CUSTOM), !blocked);
        assert_eq!(ctx.tool_available(CUSTOM), !blocked);
    }

    #[test_case(false; "trusted_pager")]
    #[test_case(true; "plugin_pager_shadow")]
    fn infrastructure_exemption_uses_the_resolved_source(plugin: bool) {
        let mut ctx = stub_ctx(&AgentMode::Build);
        let source = if plugin {
            ToolSource::Lua {
                plugin: CUSTOM.into(),
                contract: CUSTOM.into(),
                bundled: false,
            }
        } else {
            NamedMock::source()
        };
        ctx.registry
            .register_audited(
                Arc::new(NamedMock::new(PAGER, ToolAudience::all())),
                source,
                ToolEffect::ReadOnly,
            )
            .unwrap();
        ctx.profile_tool_policy = profile(json!({"default":"disabled"}));
        ctx.tool_ceiling = ToolFilter::Only(Vec::new());
        assert_eq!(ctx.tool_available(PAGER), !plugin);
    }

    #[test]
    fn readonly_dispatch_runs_only_safe_eligible_bindings() {
        smol::block_on(async {
            let mut ctx = stub_ctx(&AgentMode::ReadOnly);
            ctx.registry = registry();
            ctx.profile_tool_policy = profile(json!({"default":"eager"}));
            ctx.tool_filter = ToolFilter::All.for_mode(&ctx.mode);
            let split = ctx.registry.definitions_split_with_policy(
                &Vars::new(),
                &DescriptionContext {
                    filter: &ctx.tool_filter,
                    audience: ToolAudience::RESEARCH_SUB,
                    permissions: None,
                    space: None,
                },
                false,
                &ctx.profile_tool_policy,
                ctx.has_session_plan(),
            );
            assert!(!split.available_filter().matches(WRITE));
            let read = tool_dispatch::run(
                &ctx.registry,
                ctx.mcp.as_ref(),
                CALL.into(),
                CUSTOM,
                &json!({}),
                &ctx,
                Emit::Silent,
            )
            .await;
            assert!(!read.is_error, "{}", read.output.as_text());
            let denied = tool_dispatch::run(
                &ctx.registry,
                ctx.mcp.as_ref(),
                CALL.into(),
                WRITE,
                &json!({}),
                &ctx,
                Emit::Silent,
            )
            .await;
            assert_eq!(denied.accounting.outcome, Some(ToolOutcome::Denied));
        });
    }
}
