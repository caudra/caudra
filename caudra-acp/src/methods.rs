use agent_client_protocol_schema::ProtocolVersion;
use agent_client_protocol_schema::v1::{
    AgentCapabilities, AuthMethod, Implementation, InitializeResponse, LoadSessionResponse,
    McpCapabilities, Meta, NewSessionResponse, PromptCapabilities, SessionCapabilities,
    SessionCloseCapabilities, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectGroup, SessionConfigSelectOption, SessionDeleteCapabilities,
    SessionForkCapabilities, SessionListCapabilities, SessionMode, SessionModeId, SessionModeState,
    SessionResumeCapabilities,
};
use caudra_agent::session::control::{ControlCapabilities, UnsupportedControl};
use caudra_config::providers::ProvidersConfig;
use caudra_providers::ThinkingConfig;
use caudra_providers::model::Model;
use caudra_providers::provider::provider_display_name;
use caudra_storage::sessions::PermissionMode;
use serde_json::{Value, json};

use crate::asks::ClientProfile;
use crate::child_work::{META_CHILD_SESSIONS, META_CHILD_WORK};
use crate::compose::COMPOSE_FEATURE;
use crate::estimate::TOKENS_ESTIMATE_FEATURE;
use crate::goal_state::{GOAL_STATE_FEATURE, GoalState, META_GOAL_STATE};
use crate::implement::IMPLEMENT_PLAN_FEATURE;
use crate::notices::NOTICES_FEATURE;
use crate::observe::OBSERVE_FEATURE;
use crate::session::SessionState;
use crate::shell_control::SHELL_CONTROL_FEATURE;
use crate::task_output::TASK_OUTPUT_FEATURE;
use crate::task_queue::TASK_QUEUE_FEATURE;
use crate::transcript::SESSION_TRANSCRIPT_FEATURE;
use crate::translate::META_NAMESPACE;
use crate::turn::META_STEERING;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const AGENT_NAME: &str = "caudra";
const AGENT_TITLE: &str = "Caudra";

pub const MODE_BUILD: &str = "build";
pub const MODE_PLAN: &str = "plan";

pub const MODEL_CONFIG_ID: &str = "model";
pub const EFFORT_CONFIG_ID: &str = "effort";
pub const MODE_CONFIG_ID: &str = "mode";
pub const PERMISSIONS_CONFIG_ID: &str = "permissions";
pub const FAST_CONFIG_ID: &str = "fast";

const MODEL_NAME: &str = "Model";
const EFFORT_NAME: &str = "Effort";
const MODE_NAME: &str = "Mode";
const PERMISSIONS_NAME: &str = "Permissions";
const PERMISSIONS_DESCRIPTION: &str =
    "When a tool call needs approval. Deny rules apply in every mode.";
const FAST_NAME: &str = "Fast mode";
const FAST_DESCRIPTION: &str = "Faster output at premium rates";
const PROVIDER_SEPARATOR: char = '/';
const MODES: [(&str, &str); 2] = [(MODE_BUILD, "Build"), (MODE_PLAN, "Plan")];

pub(crate) const META_FEATURES: &str = "features";
/// A prompt may carry a PDF as an `application/pdf` blob resource.
pub(crate) const PROMPT_PDF_FEATURE: &str = "prompt/pdf";
const PROMPT_RETRY_FEATURE: &str = "promptRetry";
/// A side question may start a new thread. A session's owner that keeps its
/// own threads never offers it.
const BTW_NEW_THREAD_FEATURE: &str = "btw/newThread";
/// A side question may be about the question form waiting on an answer, with `clarify`. Only a
/// session that asks its clients as `_caudra/question`, whose form they show, offers it.
pub(crate) const BTW_CLARIFY_FEATURE: &str = "btw/clarify";
/// A side question may be the canned catch-up, with `catchUp`, and a session lists custom
/// commands a side question runs as their text.
const BTW_CATCH_UP_FEATURE: &str = "btw/catchUp";
/// A side question may be the canned summary of its thread, with `summarize`, written for the
/// main conversation or as revisions to the plan waiting for approval.
const BTW_SUMMARIZE_FEATURE: &str = "btw/summarize";
/// A side question may ask for a suggested answer to the waiting question form, with `suggest`
/// beside a `clarify` that lists its questions, and its end carries the `suggestion`. Offered
/// where `btw/clarify` is.
const BTW_SUGGEST_FEATURE: &str = "btw/suggest";
/// A client that announced `caudra/planChoice` has a prompt needing a Plan choice refused until
/// it carries `_meta.caudra.planChoice`.
pub(crate) const PLAN_CHOICE_FEATURE: &str = "prompt/planChoice";
const TASK_BACKGROUND_FEATURE: &str = "task/background";
/// `_caudra/session/revert` and `_caudra/session/fork` take an `at` anchor, a session says
/// whether it stands in a revert as `_meta.caudra.pendingRevert`, and its clients hear each
/// move as `_caudra/session/revertPending`. Offered to a structured client only, so a plain
/// one's sessions read as they did.
pub(crate) const REVERT_AT_FEATURE: &str = "session/revertAt";
pub(crate) const META_PENDING_REVERT: &str = "pendingRevert";
/// Whether a structured client draws the decision engine's decisions, as the session's
/// `[ui] show_decisions` said when it opened.
const META_SHOW_DECISIONS: &str = "showDecisions";
/// The `_caudra` extensions a structured client can build controls on; a
/// server that sends no list predates every one of them.
pub(crate) const FEATURES: [&str; 32] = [
    "queue",
    "queue/messageId",
    "queue/place",
    "queue/send",
    "queue/replace",
    "queue/details",
    "queue/content",
    "session/fork",
    "session/rewind",
    "session/retry",
    "session/rename",
    "session/list/arrangement",
    "models/favorite",
    "task/guide",
    "task/list",
    "task/transcript",
    PROMPT_PDF_FEATURE,
    "task/transcript/tail",
    "btw",
    "btw/shared",
    "session/changes",
    "mcp/resources",
    "session/new/model",
    "session/new/mode",
    "diff",
    COMPOSE_FEATURE,
    PLAN_CHOICE_FEATURE,
    TASK_BACKGROUND_FEATURE,
    OBSERVE_FEATURE,
    TOKENS_ESTIMATE_FEATURE,
    TASK_OUTPUT_FEATURE,
    SHELL_CONTROL_FEATURE,
];

const SESSION_CONTROLS: [&str; 11] = [
    "hooks",
    "goal",
    "autopilot",
    "session/revert",
    "session/unrevert",
    "session/liveSwitch",
    "session/retryNow",
    "session/compact",
    "session/cancel",
    "queue/lanes",
    "btw/tasks",
];

/// `meta` with the features of session `state` in `_meta.caudra`, as `client` is offered them,
/// and whether the session stands in a revert where `client` is offered
/// [`REVERT_AT_FEATURE`].
pub(crate) fn session_meta(
    state: &SessionState,
    meta: Option<Meta>,
    client: &ClientProfile,
) -> Meta {
    let mut meta = meta.unwrap_or_default();
    let features = session_features(state, &state.owner.control().capabilities(), client);
    let caudra = meta
        .entry(META_NAMESPACE.to_owned())
        .or_insert_with(|| json!({}));
    if features.contains(&REVERT_AT_FEATURE) {
        caudra[META_PENDING_REVERT] = json!(state.owner.handle().revert_pending().get());
    }
    if features.contains(&GOAL_STATE_FEATURE) {
        state.goal_changes();
        let handle = state.owner.handle();
        caudra[META_GOAL_STATE] = json!(GoalState::read(&handle.goal, handle.autopilot.as_ref()));
    }
    if client.structured {
        caudra[META_SHOW_DECISIONS] = json!(state.show_decisions);
    }
    caudra[META_FEATURES] = json!(features);
    meta
}

/// The features of session `state` whose control offers `capabilities`, as `client` is offered
/// them.
fn session_features(
    state: &SessionState,
    capabilities: &ControlCapabilities,
    client: &ClientProfile,
) -> Vec<&'static str> {
    FEATURES
        .into_iter()
        .chain(SESSION_CONTROLS)
        .chain([PROMPT_RETRY_FEATURE])
        .chain([
            BTW_NEW_THREAD_FEATURE,
            BTW_CLARIFY_FEATURE,
            BTW_CATCH_UP_FEATURE,
            BTW_SUMMARIZE_FEATURE,
            BTW_SUGGEST_FEATURE,
        ])
        .chain(client.task_queue.then_some(TASK_QUEUE_FEATURE))
        .chain(client.structured.then_some(REVERT_AT_FEATURE))
        .chain(client.structured.then_some(GOAL_STATE_FEATURE))
        .chain(client.structured.then_some(NOTICES_FEATURE))
        .chain(client.structured.then_some(SESSION_TRANSCRIPT_FEATURE))
        .chain(client.task_queue.then_some(IMPLEMENT_PLAN_FEATURE))
        .filter(|feature| {
            let requires: &[UnsupportedControl] = match *feature {
                "queue" | "queue/messageId" | "queue/lanes" | "queue/details"
                | PROMPT_RETRY_FEATURE => &[UnsupportedControl::Queue],
                "queue/place" | "queue/send" | "queue/replace" | "queue/content" => {
                    &[UnsupportedControl::Queue, UnsupportedControl::QueuedPrompts]
                }
                "session/fork" => &[UnsupportedControl::Fork],
                "session/rewind" => &[UnsupportedControl::Rewind],
                "session/retry" => &[UnsupportedControl::Rewind, UnsupportedControl::Queue],
                "session/rename" => &[UnsupportedControl::Title],
                "task/guide" => &[UnsupportedControl::TaskGuidance],
                "hooks" => &[UnsupportedControl::Hook],
                "goal" => &[
                    UnsupportedControl::GoalState,
                    UnsupportedControl::GoalAdmission,
                ],
                GOAL_STATE_FEATURE => &[UnsupportedControl::GoalState],
                "autopilot" => &[UnsupportedControl::Autopilot],
                "session/revert" | REVERT_AT_FEATURE => &[UnsupportedControl::Revert],
                "session/unrevert" => &[UnsupportedControl::Unrevert],
                "session/liveSwitch" => &[UnsupportedControl::LiveSwitch],
                "session/retryNow" => &[UnsupportedControl::RetryNow],
                "session/compact" => &[UnsupportedControl::Compact],
                "session/cancel" => &[UnsupportedControl::CancelAll],
                BTW_CLARIFY_FEATURE | BTW_SUGGEST_FEATURE if !state.asks_natively() => {
                    return false;
                }
                "btw"
                | "btw/shared"
                | "btw/tasks"
                | BTW_NEW_THREAD_FEATURE
                | BTW_CLARIFY_FEATURE
                | BTW_CATCH_UP_FEATURE
                | BTW_SUMMARIZE_FEATURE
                | BTW_SUGGEST_FEATURE => &[UnsupportedControl::AsideThreads],
                PLAN_CHOICE_FEATURE => &[UnsupportedControl::PlanChoice],
                IMPLEMENT_PLAN_FEATURE => &[UnsupportedControl::Queue],
                "task/transcript"
                | "task/transcript/tail"
                | TASK_BACKGROUND_FEATURE
                | TASK_OUTPUT_FEATURE
                | SHELL_CONTROL_FEATURE
                    if state.owner.background().is_none() =>
                {
                    return false;
                }
                TASK_QUEUE_FEATURE => &[UnsupportedControl::TaskGuidance],
                COMPOSE_FEATURE => &[UnsupportedControl::ClientSpend],
                _ => &[],
            };
            requires
                .iter()
                .all(|capability| capabilities.supports(capability))
        })
        .collect()
}

struct PermissionChoice {
    mode: PermissionMode,
    id: &'static str,
    name: &'static str,
    description: &'static str,
}

/// Ask first so a mode the session cannot name falls back to the safest.
const PERMISSION_MODES: [PermissionChoice; 3] = [
    PermissionChoice {
        mode: PermissionMode::Ask,
        id: "ask",
        name: "Ask",
        description: "Ask before each call that needs approval",
    },
    PermissionChoice {
        mode: PermissionMode::Auto,
        id: "auto",
        name: "Auto",
        description: "The decision engine screens calls before asking",
    },
    PermissionChoice {
        mode: PermissionMode::Yolo,
        id: "yolo",
        name: "YOLO",
        description: "Run every call without asking",
    },
];

/// `catalog` rides in `_meta.caudra`, so a client can offer models before it
/// opens a session. Only a `structured` client is told [`FEATURES`], so the
/// answer other clients read stays as it was.
pub fn initialize_response(
    auth_method: AuthMethod,
    catalog: Value,
    structured: bool,
) -> InitializeResponse {
    let mut extensions = json!({ META_STEERING: true, META_CHILD_WORK: true });
    if structured {
        extensions[META_FEATURES] = json!(FEATURES);
    }
    InitializeResponse::new(ProtocolVersion::V1)
        .agent_capabilities(
            AgentCapabilities::new()
                .load_session(true)
                .prompt_capabilities(PromptCapabilities::new().image(true).embedded_context(true))
                .mcp_capabilities(McpCapabilities::new().http(true))
                .session_capabilities(
                    SessionCapabilities::new()
                        .list(SessionListCapabilities::new())
                        .resume(SessionResumeCapabilities::new())
                        .close(SessionCloseCapabilities::new())
                        .delete(SessionDeleteCapabilities::new())
                        .fork(SessionForkCapabilities::new()),
                )
                .meta(Meta::from_iter([(META_NAMESPACE.to_owned(), extensions)])),
        )
        .auth_methods(vec![auth_method])
        .agent_info(Implementation::new(AGENT_NAME, VERSION).title(AGENT_TITLE.to_owned()))
        .meta(Meta::from_iter([(META_NAMESPACE.to_owned(), catalog)]))
}

pub(crate) fn advertise_child_sessions(response: &mut InitializeResponse) {
    if let Some(extensions) = response
        .agent_capabilities
        .meta
        .as_mut()
        .and_then(|meta| meta.get_mut(META_NAMESPACE))
        .and_then(Value::as_object_mut)
    {
        extensions.insert(META_CHILD_SESSIONS.into(), true.into());
    }
}

pub fn mode_state(current: &str) -> SessionModeState {
    SessionModeState::new(
        SessionModeId::from(current.to_string()),
        MODES
            .iter()
            .map(|(id, name)| SessionMode::new(SessionModeId::from(*id), *name))
            .collect(),
    )
}

pub fn new_session_response(session_id: &str) -> NewSessionResponse {
    NewSessionResponse::new(session_id.to_string()).modes(mode_state(MODE_BUILD))
}

pub fn load_session_response() -> LoadSessionResponse {
    LoadSessionResponse::new().modes(mode_state(MODE_BUILD))
}

/// What a session's config options are built from.
pub struct SessionSettings<'a> {
    pub model: &'a Model,
    pub model_specs: &'a [String],
    pub thinking: &'a ThinkingConfig,
    pub fast: bool,
    pub mode_id: &'a str,
    pub permission_mode: &'a PermissionMode,
    /// Whether the client renders boolean options.
    pub boolean_options: bool,
}

/// Every option the session offers, always in the same order, so a client
/// that diffs the list sees only what changed.
pub fn config_options(settings: &SessionSettings<'_>) -> Vec<SessionConfigOption> {
    let model = settings.model;
    let mut options = vec![model_config_option(
        &model.spec(),
        settings.model_specs,
        &ProvidersConfig::load(),
    )];
    options.extend(effort_config_option(model, settings.thinking));
    options.push(mode_config_option(settings.mode_id));
    options.push(permissions_config_option(settings.permission_mode));
    if settings.boolean_options && model.supports_fast() {
        options.push(
            SessionConfigOption::boolean(FAST_CONFIG_ID, FAST_NAME, settings.fast)
                .description(FAST_DESCRIPTION)
                .category(SessionConfigOptionCategory::ModelConfig),
        );
    }
    options
}

/// Grouped by provider, each value a `provider/model` spec. The current model
/// is listed even when discovery has not reached it yet.
pub fn model_config_option(
    current: &str,
    specs: &[String],
    providers: &ProvidersConfig,
) -> SessionConfigOption {
    let listed = specs.iter().any(|spec| spec == current);
    let current_first = (!listed).then_some(current);
    let mut groups: Vec<SessionConfigSelectGroup> = Vec::new();
    for spec in current_first
        .into_iter()
        .chain(specs.iter().map(String::as_str))
    {
        let (provider, model) = split_spec(spec);
        let option = SessionConfigSelectOption::new(spec.to_owned(), model.to_owned());
        match groups
            .iter_mut()
            .find(|group| group.group.0.as_ref() == provider)
        {
            Some(group) => group.options.push(option),
            None => groups.push(SessionConfigSelectGroup::new(
                provider.to_owned(),
                provider_display_name(provider, providers),
                vec![option],
            )),
        }
    }
    SessionConfigOption::select(MODEL_CONFIG_ID, MODEL_NAME, current.to_owned(), groups)
        .category(SessionConfigOptionCategory::Model)
}

/// A `provider/model` spec's provider slug and model id.
pub fn split_spec(spec: &str) -> (&str, &str) {
    spec.split_once(PROVIDER_SEPARATOR).unwrap_or(("", spec))
}

/// The levels the TUI's thinking picker offers on `model`, on the one that
/// sends what `thinking` sends. `None` for a model that cannot reason.
pub fn effort_config_option(
    model: &Model,
    thinking: &ThinkingConfig,
) -> Option<SessionConfigOption> {
    let choices = effort_levels(model);
    let current = current_effort(model, thinking, &choices)?.to_string();
    let options: Vec<SessionConfigSelectOption> = choices
        .iter()
        .map(|choice| SessionConfigSelectOption::new(choice.to_string(), choice.to_string()))
        .collect();
    Some(
        SessionConfigOption::select(EFFORT_CONFIG_ID, EFFORT_NAME, current, options)
            .category(SessionConfigOptionCategory::ThoughtLevel),
    )
}

/// The choice among `choices` that sends what `thinking` sends, else the first.
pub(crate) fn current_effort<'a>(
    model: &Model,
    thinking: &ThinkingConfig,
    choices: &'a [ThinkingConfig],
) -> Option<&'a ThinkingConfig> {
    thinking
        .matching_choice(model, choices)
        .or_else(|| choices.first())
}

/// The levels the effort option offers on `model`, none when it cannot reason.
pub fn effort_levels(model: &Model) -> Vec<ThinkingConfig> {
    if !model.supports_thinking() {
        return Vec::new();
    }
    ThinkingConfig::choices(model)
}

/// The level `value` names on `model`, as the effort option lists it.
pub fn effort_choice(model: &Model, value: &str) -> Option<ThinkingConfig> {
    ThinkingConfig::choices(model)
        .into_iter()
        .find(|choice| choice.to_string() == value)
}

pub fn mode_config_option(current: &str) -> SessionConfigOption {
    let options: Vec<SessionConfigSelectOption> = MODES
        .iter()
        .map(|(id, name)| SessionConfigSelectOption::new(*id, *name))
        .collect();
    SessionConfigOption::select(MODE_CONFIG_ID, MODE_NAME, current.to_owned(), options)
        .category(SessionConfigOptionCategory::Mode)
}

pub fn permissions_config_option(current: &PermissionMode) -> SessionConfigOption {
    let options: Vec<SessionConfigSelectOption> = PERMISSION_MODES
        .iter()
        .map(|choice| {
            SessionConfigSelectOption::new(choice.id, choice.name).description(choice.description)
        })
        .collect();
    SessionConfigOption::select(
        PERMISSIONS_CONFIG_ID,
        PERMISSIONS_NAME,
        permission_mode_id(current),
        options,
    )
    .description(PERMISSIONS_DESCRIPTION)
}

/// The value id the `permissions` option names `mode` by.
pub fn permission_mode_id(mode: &PermissionMode) -> &'static str {
    PERMISSION_MODES
        .iter()
        .find(|choice| choice.mode == *mode)
        .map_or(PERMISSION_MODES[0].id, |choice| choice.id)
}

pub fn permission_mode(value: &str) -> Option<PermissionMode> {
    PERMISSION_MODES
        .iter()
        .find(|choice| choice.id == value)
        .map(|choice| choice.mode.clone())
}

#[cfg(test)]
mod tests {
    use caudra_config::providers::{Protocol, ProviderDef};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::test_support::{
        FAST_SPEC, LEVELS, OFFLINE_SPEC, SELECTED_SPEC, TestServer, effort_model,
    };

    const OFF: &str = "off";
    const UNLISTED: &str = "openai/unlisted-model";
    const QUEUED_PROMPT_FEATURES: [&str; 4] = [
        "queue/place",
        "queue/send",
        "queue/replace",
        "queue/content",
    ];

    #[test_case(true => true ; "a_session_on_this_machine")]
    #[test_case(false => false ; "a_tab_linked_to_another_host")]
    fn the_queued_prompt_features_follow_the_control(reads_queued_prompts: bool) -> bool {
        let test = TestServer::with_session();
        let capabilities = ControlCapabilities::matching(|capability| {
            reads_queued_prompts || *capability != UnsupportedControl::QueuedPrompts
        });

        let features = session_features(test.session(), &capabilities, &ClientProfile::default());

        let offered = QUEUED_PROMPT_FEATURES.map(|feature| features.contains(&feature));
        assert!(features.contains(&"queue"));
        assert!(offered.iter().all(|&shown| shown == offered[0]));
        offered[0]
    }

    #[test_case(true => true ; "a_host_that_holds_a_prompt_for_it")]
    #[test_case(false => false ; "a_host_without_queue_control")]
    fn prompt_retry_is_a_session_feature(queue: bool) -> bool {
        let test = TestServer::with_session();
        let capabilities = ControlCapabilities::matching(|capability| {
            queue || *capability != UnsupportedControl::Queue
        });
        let features = session_features(test.session(), &capabilities, &ClientProfile::default());
        assert!(!FEATURES.contains(&PROMPT_RETRY_FEATURE));
        features.contains(&PROMPT_RETRY_FEATURE)
    }

    #[test_case(true => true ; "a_host_that_holds_a_prompt_for_it")]
    #[test_case(false => false ; "a_tab_linked_to_another_host")]
    fn the_plan_choice_feature_follows_the_control(holds_plan_choice: bool) -> bool {
        let test = TestServer::with_session();
        let capabilities = ControlCapabilities::matching(|capability| {
            holds_plan_choice || *capability != UnsupportedControl::PlanChoice
        });

        session_features(test.session(), &capabilities, &ClientProfile::default())
            .contains(&PLAN_CHOICE_FEATURE)
    }

    #[test_case(true, true => true ; "a_client_that_announced_it")]
    #[test_case(false, true => false ; "a_client_that_never_did")]
    #[test_case(true, false => false ; "a_session_without_task_guidance")]
    fn task_queue_is_listed_only_to_a_client_that_announced_it(
        task_queue: bool,
        guides_tasks: bool,
    ) -> bool {
        let test = TestServer::with_session();
        let capabilities = ControlCapabilities::matching(|capability| {
            guides_tasks || *capability != UnsupportedControl::TaskGuidance
        });

        let client = ClientProfile {
            task_queue,
            ..ClientProfile::default()
        };
        let features = session_features(test.session(), &capabilities, &client);

        assert!(!FEATURES.contains(&TASK_QUEUE_FEATURE));
        features.contains(&TASK_QUEUE_FEATURE)
    }

    #[test_case(true, true => true ; "a_structured_client_of_an_owner_that_reverts")]
    #[test_case(false, true => false ; "a_plain_client")]
    #[test_case(true, false => false ; "an_owner_that_cannot_revert")]
    fn revert_at_is_offered_only_to_a_structured_client_where_reverts_go_through(
        structured: bool,
        reverts: bool,
    ) -> bool {
        let test = TestServer::with_session();
        let capabilities = ControlCapabilities::matching(|capability| {
            reverts || *capability != UnsupportedControl::Revert
        });
        let client = ClientProfile {
            structured,
            ..ClientProfile::default()
        };

        let features = session_features(test.session(), &capabilities, &client);

        assert!(!FEATURES.contains(&REVERT_AT_FEATURE));
        features.contains(&REVERT_AT_FEATURE)
    }

    #[test_case(true => Some(json!(false)) ; "a_structured_client_hears_it")]
    #[test_case(false => None ; "a_plain_client_reads_as_before")]
    fn pending_revert_rides_with_the_feature(structured: bool) -> Option<Value> {
        let test = TestServer::with_session();
        let client = ClientProfile {
            structured,
            ..ClientProfile::default()
        };

        let meta = session_meta(test.session(), None, &client);

        meta[META_NAMESPACE].get(META_PENDING_REVERT).cloned()
    }

    #[test_case(true, true => Some(json!(true)) ; "a_structured_client_of_a_session_that_shows_them")]
    #[test_case(true, false => Some(json!(false)) ; "a_structured_client_of_a_session_that_hides_them")]
    #[test_case(false, true => None ; "a_plain_client_reads_as_before")]
    fn show_decisions_rides_on_a_structured_clients_session_meta(
        structured: bool,
        shown: bool,
    ) -> Option<Value> {
        let mut test = TestServer::with_session();
        test.session_mut().show_decisions = shown;
        let client = ClientProfile {
            structured,
            ..ClientProfile::default()
        };

        let meta = session_meta(test.session(), None, &client);

        meta[META_NAMESPACE].get(META_SHOW_DECISIONS).cloned()
    }

    #[test_case(true, true => true; "structured_owner")]
    #[test_case(false, true => false; "plain_client")]
    #[test_case(true, false => false; "unsupported_owner")]
    fn goal_state_feature_requires_a_structured_client_and_goal_reads(
        structured: bool,
        goal: bool,
    ) -> bool {
        let test = TestServer::with_session();
        let capabilities = ControlCapabilities::matching(|capability| {
            goal || *capability != UnsupportedControl::GoalState
        });
        let client = ClientProfile {
            structured,
            ..ClientProfile::default()
        };
        session_features(test.session(), &capabilities, &client).contains(&GOAL_STATE_FEATURE)
    }

    #[test_case(NOTICES_FEATURE, true => true ; "notices_to_a_structured_client")]
    #[test_case(NOTICES_FEATURE, false => false ; "notices_to_a_plain_client")]
    #[test_case(SESSION_TRANSCRIPT_FEATURE, true => true ; "transcript_pages_to_a_structured_client")]
    #[test_case(SESSION_TRANSCRIPT_FEATURE, false => false ; "transcript_pages_to_a_plain_client")]
    fn structured_features_are_offered_only_to_a_structured_client(
        feature: &str,
        structured: bool,
    ) -> bool {
        let test = TestServer::with_session();
        let client = ClientProfile {
            structured,
            ..ClientProfile::default()
        };

        let features = session_features(
            test.session(),
            &test.session().owner.control().capabilities(),
            &client,
        );

        assert!(!FEATURES.contains(&feature));
        features.contains(&feature)
    }

    #[test_case(false; "plain_meta_unchanged")]
    #[test_case(true; "structured_meta_seeded")]
    fn goal_state_metadata_reads_the_owners_current_goal(structured: bool) {
        const CONDITION: &str = "all parser tests pass";
        let test = TestServer::with_session();
        let handle = test.session().owner.handle();
        let goal = handle.goal.set_pending_kickoff(CONDITION).unwrap();
        let client = ClientProfile {
            structured,
            ..ClientProfile::default()
        };
        let meta = session_meta(test.session(), None, &client);
        let actual = meta[META_NAMESPACE].get(META_GOAL_STATE);
        if structured {
            assert_eq!(
                actual,
                Some(&json!({
                    "revision": handle.goal.revision(),
                    "goal": {
                        "number": goal.goal, "condition": CONDITION, "phase": "waiting",
                        "evaluations": 0, "lastVerdict": null, "lastReason": null,
                        "kickoffPending": true, "setAtMs": goal.set_at_ms
                    },
                    "autopilot": {"engaged": false, "ownsGoal": false}
                }))
            );
        } else {
            assert_eq!(actual, None);
        }
    }

    #[test_case(false, false, true => false ; "a_session_asking_through_client_forms")]
    #[test_case(true, false, true => true ; "a_tabs_session")]
    #[test_case(false, true, true => true ; "a_session_whose_client_answers_native_questions")]
    #[test_case(false, true, false => false ; "an_owner_without_side_threads")]
    fn btw_clarify_is_listed_only_where_the_session_asks_natively(
        tab: bool,
        native_questions: bool,
        aside_threads: bool,
    ) -> bool {
        let mut test = TestServer::with_session();
        test.session_mut().tab = tab;
        test.session_mut().native_questions = native_questions;
        let capabilities = ControlCapabilities::matching(|capability| {
            aside_threads || *capability != UnsupportedControl::AsideThreads
        });

        let features = session_features(test.session(), &capabilities, &ClientProfile::default());
        let clarify = features.contains(&BTW_CLARIFY_FEATURE);
        assert_eq!(features.contains(&BTW_SUGGEST_FEATURE), clarify);
        clarify
    }

    #[test]
    fn headless_session_features_exclude_controls_its_gate_refuses() {
        let test = TestServer::with_session();
        let features = session_features(
            test.session(),
            &test.session().owner.control().capabilities(),
            &ClientProfile::default(),
        );
        assert!(features.contains(&"session/rename"));
        assert!(features.contains(&"session/rewind"));
        assert!(features.contains(&"session/compact"));
        for feature in [
            "queue",
            "queue/messageId",
            "queue/lanes",
            "session/fork",
            "session/retry",
            "session/cancel",
            "session/liveSwitch",
            "session/retryNow",
            "session/revert",
            "session/unrevert",
            "goal",
        ] {
            assert!(features.contains(&feature), "{feature}");
        }
        for feature in [
            "autopilot",
            "btw",
            "btw/shared",
            "btw/tasks",
            BTW_NEW_THREAD_FEATURE,
            BTW_CLARIFY_FEATURE,
            BTW_CATCH_UP_FEATURE,
            BTW_SUMMARIZE_FEATURE,
            BTW_SUGGEST_FEATURE,
            "hooks",
        ] {
            assert!(!features.contains(&feature), "{feature}");
        }
    }

    fn settings<'a>(
        model: &'a Model,
        thinking: &'a ThinkingConfig,
        permission_mode: &'a PermissionMode,
        boolean_options: bool,
    ) -> SessionSettings<'a> {
        SessionSettings {
            model,
            model_specs: &[],
            thinking,
            fast: false,
            mode_id: MODE_BUILD,
            permission_mode,
            boolean_options,
        }
    }

    fn ids(options: &[SessionConfigOption]) -> Vec<String> {
        options.iter().map(|option| option.id.to_string()).collect()
    }

    fn select(option: &SessionConfigOption) -> (String, Vec<String>) {
        let json = serde_json::to_value(option).unwrap();
        let values = json["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap().to_owned())
            .collect();
        (json["currentValue"].as_str().unwrap().to_owned(), values)
    }

    #[test_case(effort_model(&LEVELS, true), false, &[MODEL_CONFIG_ID, EFFORT_CONFIG_ID, MODE_CONFIG_ID, PERMISSIONS_CONFIG_ID] ; "reasoning_model")]
    #[test_case(Model { thinking_override: Some(caudra_providers::ThinkingSupport::No), ..effort_model(&LEVELS, true) }, false, &[MODEL_CONFIG_ID, MODE_CONFIG_ID, PERMISSIONS_CONFIG_ID] ; "model_without_reasoning")]
    #[test_case(Model::from_spec(FAST_SPEC).unwrap(), true, &[MODEL_CONFIG_ID, EFFORT_CONFIG_ID, MODE_CONFIG_ID, PERMISSIONS_CONFIG_ID, FAST_CONFIG_ID] ; "fast_model_for_a_boolean_client")]
    #[test_case(Model::from_spec(FAST_SPEC).unwrap(), false, &[MODEL_CONFIG_ID, EFFORT_CONFIG_ID, MODE_CONFIG_ID, PERMISSIONS_CONFIG_ID] ; "fast_model_for_a_select_only_client")]
    fn options_offer_what_the_model_and_client_support(
        model: Model,
        boolean_options: bool,
        expected: &[&str],
    ) {
        let options = config_options(&settings(
            &model,
            &ThinkingConfig::Off,
            &PermissionMode::Ask,
            boolean_options,
        ));
        assert_eq!(ids(&options), expected);
    }

    #[test_case(true, &[OFF, "low", "medium", "high"] ; "a_model_that_can_stop_offers_off")]
    #[test_case(false, &LEVELS ; "a_model_that_cannot_stop_offers_only_levels")]
    fn effort_lists_the_thinking_pickers_rows(toggle: bool, expected: &[&str]) {
        let model = effort_model(&LEVELS, toggle);
        let option = effort_config_option(&model, &ThinkingConfig::Off).unwrap();
        assert_eq!(select(&option).1, expected);
    }

    /// The level stays as asked, so it snaps per model and comes back when the
    /// model that declares it does.
    #[test_case(&LEVELS, "high" ; "snaps_to_the_top_of_a_shorter_ladder")]
    #[test_case(&["low", "medium", "high", "xhigh"], "xhigh" ; "kept_where_declared")]
    #[test_case(&["medium"], "medium" ; "lands_on_the_only_level")]
    fn effort_shows_the_level_the_model_sends(levels: &[&str], expected: &str) {
        let asked = ThinkingConfig::Effort("xhigh".into());
        let option = effort_config_option(&effort_model(levels, false), &asked).unwrap();
        assert_eq!(select(&option).0, expected);
    }

    #[test_case(PermissionMode::Ask, "ask" ; "ask")]
    #[test_case(PermissionMode::Auto, "auto" ; "auto")]
    #[test_case(PermissionMode::Yolo, "yolo" ; "yolo")]
    fn permissions_offer_every_mode_on_the_current_one(mode: PermissionMode, expected: &str) {
        let (current, values) = select(&permissions_config_option(&mode));
        assert_eq!(current, expected);
        assert_eq!(values, ["ask", "auto", "yolo"]);
        assert_eq!(permission_mode(expected), Some(mode));
    }

    fn groups(option: &SessionConfigOption) -> Value {
        let json = serde_json::to_value(option).unwrap();
        json["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|group| {
                let values: Vec<&Value> = group["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|choice| &choice["value"])
                    .collect();
                json!({"group": group["group"], "values": values})
            })
            .collect()
    }

    #[test_case(SELECTED_SPEC, json!([
        {"group": "openai", "values": [OFFLINE_SPEC, SELECTED_SPEC]},
        {"group": "anthropic", "values": [FAST_SPEC]},
    ]) ; "listed_model")]
    #[test_case(UNLISTED, json!([
        {"group": "openai", "values": [UNLISTED, OFFLINE_SPEC, SELECTED_SPEC]},
        {"group": "anthropic", "values": [FAST_SPEC]},
    ]) ; "unlisted_model_leads_its_provider")]
    fn models_are_grouped_by_provider(current: &str, expected: Value) {
        let specs = [OFFLINE_SPEC, FAST_SPEC, SELECTED_SPEC].map(str::to_owned);
        let option = model_config_option(current, &specs, &ProvidersConfig::default());
        assert_eq!(groups(&option), expected);
    }

    #[test]
    fn a_group_shows_the_providers_display_name() {
        const CUSTOM: &str = "ninfer-4090";
        const CUSTOM_SPEC: &str = "ninfer-4090/served";
        const CUSTOM_NAME: &str = "Ninfer 4090";
        const CUSTOM_URL: &str = "http://localhost:9000/v1";
        const RENAMED_BUILTIN: &str = "Work Anthropic";
        let mut providers = ProvidersConfig::default();
        providers.upsert(
            CUSTOM.to_owned(),
            ProviderDef {
                display_name: Some(CUSTOM_NAME.to_owned()),
                protocol: Some(Protocol::Openai),
                base_url: Some(CUSTOM_URL.to_owned()),
                ..ProviderDef::default()
            },
        );
        providers.upsert(
            split_spec(FAST_SPEC).0.to_owned(),
            ProviderDef {
                display_name: Some(RENAMED_BUILTIN.to_owned()),
                ..ProviderDef::default()
            },
        );
        let specs = [CUSTOM_SPEC, FAST_SPEC].map(str::to_owned);

        let option = model_config_option(FAST_SPEC, &specs, &providers);

        let names: Vec<String> = serde_json::to_value(&option).unwrap()["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|group| group["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, [CUSTOM_NAME, RENAMED_BUILTIN]);
    }
}
