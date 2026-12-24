use std::path::Path;
use std::sync::Arc;

use caudra_config::spaces::SpaceContext;
use caudra_config::{AgentConfig, ModelPolicy};
use caudra_providers::model::Model;
use caudra_providers::provider::{Provider, available_default, from_model_async};
use caudra_providers::{CacheKey, RequestOptions, ThinkingConfig};
use caudra_storage::StateDir;
use caudra_storage::model::read_model;
use caudra_storage::prefs::SelectionPrefs;
use caudra_storage::sessions::StoredMode;
use caudra_storage::usage_ledger::LedgerPurpose;

use super::Host;
use crate::agent::{
    Instructions, build_system_prompt, load_instructions, sees_learned_instructions,
};
use crate::context::RequestPrefix;
use crate::memory::baseline::MemoryBaseline;
use crate::memory::collections::Collections;
use crate::permissions::PermissionManager;
use crate::prompt::ResolvedSlots;
use crate::spaces;
use crate::template::env_vars_at;
use crate::tools::execution::{configure_declared, execution_slots};
use crate::tools::native::memory::permission_rules;
use crate::tools::{
    DescriptionContext, FileReadTracker, ToolAudience, ToolContext, ToolFilter, standalone_tool_ctx,
};
use crate::{AgentMode, CancelToken, EventSender, McpSession, PermissionsConfig};

const PURPOSE: &str = LedgerPurpose::Incognito.storage_name();
const NO_MODEL: &str = "No model is available. Sign in to a provider or choose a model.";
const MODEL_NOT_ALLOWED: &str = "Your model policy does not allow";
const INVALID_MODEL: &str = "Not a valid model";
const PERMISSIONS_UNREADABLE: &str = "Cannot read the permission settings";
const SETUP_STOPPED: &str = "The chat stopped before it started.";
const UNKNOWN_EFFORT: &str = "No such effort on";

struct Project {
    instructions: Instructions,
    memory: Option<String>,
    permissions: PermissionsConfig,
}

pub(super) async fn prepare(
    host: Host,
    cwd: &Path,
    cache_key: Option<CacheKey>,
    events: EventSender,
    cancel: CancelToken,
) -> Result<(ToolContext, RequestPrefix), String> {
    let space = cancel
        .race(smol::unblock({
            let (state, cwd) = (host.state.clone(), cwd.to_path_buf());
            move || spaces::enter(&state, None, None, &cwd)
        }))
        .await
        .map_err(|_| SETUP_STOPPED.to_owned())?
        .map_err(|error| error.to_string())?;
    let model_policy = Arc::new(host.model_policy.within(&space));
    let mut model = chosen_model(&host, &model_policy)?;
    let provider: Arc<dyn Provider> = Arc::from(
        cancel
            .race(from_model_async(&mut model, host.timeouts))
            .await
            .map_err(|_| SETUP_STOPPED.to_owned())?
            .map_err(|error| error.to_string())?,
    );
    let thinking = thinking(&host, &model)?;
    let allows_yolo = host.allows_yolo();
    let config = AgentConfig {
        eager_tool_dispatch: false,
        tool_json_repair: false,
        memory_nudges: false,
        ..host.config
    };
    let mut project = smol::unblock({
        let (state, cwd, config) = (host.state.clone(), cwd.to_path_buf(), config.clone());
        let space = space.clone();
        move || read_project(&state, &cwd, &config, &space)
    })
    .await?;
    project.permissions.yolo = (project.permissions.yolo || host.yolo) && allows_yolo;
    let permissions = PermissionManager::new_nonpersistent(
        project.permissions,
        cwd.to_path_buf(),
        host.plugin_rules,
    );
    permissions.enter(&space);
    let mut ctx = standalone_tool_ctx(
        &AgentMode::ReadOnly,
        &events,
        cancel,
        Arc::new(permissions),
        FileReadTracker::fresh(),
        None,
        host.registry,
    );
    let model = Arc::new(model);
    ctx.provider = Arc::clone(&provider);
    ctx.chat_provider = Arc::clone(&provider);
    ctx.model = Arc::clone(&model);
    ctx.chat_model = Arc::clone(&model);
    ctx.task_environment = env_vars_at(cwd).within(space.shown().space());
    ctx.loaded_instructions = project.instructions.loaded;
    ctx.mcp = host
        .mcp
        .map(|handle| McpSession::new(handle, &space).with_config_tools(&config));
    ctx.timeouts = host.timeouts;
    ctx.model_policy = model_policy;
    ctx.opts = RequestOptions {
        thinking,
        ..RequestOptions::for_purpose(PURPOSE, &space)
    };
    ctx.space = space;
    ctx.tool_ceiling = ToolFilter::ceiling_from_config(&config, &[]);
    ctx.config = config;
    ctx.tool_filter = super::filter(&ctx);

    let mut tools = ctx
        .registry
        .definitions_split_with_policy(
            &ctx.task_environment,
            &DescriptionContext {
                filter: &ctx.tool_filter,
                audience: ToolAudience::MAIN,
                permissions: Some(&ctx.permissions),
                space: Some(&ctx.space.shown()),
            },
            model.supports_tool_examples(),
            &ctx.profile_tool_policy,
            false,
        )
        .declared;
    configure_declared(&mut tools, &ctx.config, false, false);
    let slots = execution_slots(&ResolvedSlots::default(), &ctx.config, false, false, &tools);
    let system = build_system_prompt(
        &project.instructions.text,
        &slots,
        &ctx.tool_filter,
        None,
        project.memory.as_deref(),
    );
    let prefix = RequestPrefix {
        provider,
        model: Model::clone(&model),
        system,
        tools,
        opts: ctx.opts.clone(),
        cache_key,
        plan: None,
    };
    Ok((ctx, prefix))
}

fn chosen_model(host: &Host, policy: &ModelPolicy) -> Result<Model, String> {
    let spec = host
        .model
        .clone()
        .or_else(|| read_model(&host.state, StoredMode::Build).filter(|spec| policy.allows(spec)))
        .or_else(|| host.default_model.clone());
    match spec {
        Some(spec) if !policy.allows(&spec) => Err(format!("{MODEL_NOT_ALLOWED} {spec}.")),
        Some(spec) => Model::from_spec(&spec).map_err(|error| format!("{INVALID_MODEL}: {error}")),
        None => available_default(policy).ok_or_else(|| NO_MODEL.to_owned()),
    }
}

/// The effort the chat asked for, else the one a new session on `model` opens on: the
/// configured `always_thinking`, else the level last chosen for the model.
fn thinking(host: &Host, model: &Model) -> Result<ThinkingConfig, String> {
    if let Some(effort) = &host.effort {
        return ThinkingConfig::choices(model)
            .into_iter()
            .find(|choice| choice.to_string() == *effort)
            .ok_or_else(|| format!("{UNKNOWN_EFFORT} {}: {effort}", model.spec()));
    }
    Ok(host
        .thinking
        .clone()
        .or_else(|| {
            SelectionPrefs::shared(&host.state)
                .thinking(&model.spec())
                .filter(|_| model.supports_thinking())
                .map(ThinkingConfig::from)
        })
        .unwrap_or_default())
}

fn read_project(
    state: &StateDir,
    cwd: &Path,
    config: &AgentConfig,
    space: &SpaceContext,
) -> Result<Project, String> {
    let mut permissions = caudra_config::try_load_permissions(cwd)
        .map_err(|error| format!("{PERMISSIONS_UNREADABLE}: {error}"))?;
    let mut collections = Collections::open_read_only(state, cwd, space);
    if config.no_global_memory {
        collections = collections.without_shared();
    }
    let rules = permission_rules(&collections);
    permissions
        .rules
        .extend(rules.into_iter().flat_map(|(_, rules)| rules));
    let memory = MemoryBaseline::adopt(collections, None, config.memory.index)
        .view()
        .map(str::to_owned);
    Ok(Project {
        instructions: load_instructions(&cwd.to_string_lossy(), sees_learned_instructions(space)),
        memory,
        permissions,
    })
}
