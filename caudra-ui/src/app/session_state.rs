use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_agent::autopilot::AutopilotHandle;
use caudra_agent::prompt::profile::{BUILTIN_PROFILE_NAME, SystemPromptProfile};
use caudra_agent::{GoalHandle, OpenTurn, recover_session_activity};
use caudra_config::ModelPolicy;
use caudra_providers::provider::adjust_model;
use caudra_providers::{Model, ThinkingConfig, Timeouts, TokenUsage, settle_session};
use caudra_storage::StateDir;
use caudra_storage::sessions::{StoredMode, StoredPlanTarget};

use crate::AppSession;

use super::mode::{Mode, PlanState};
use super::prefs::Prefs;

pub(crate) struct SessionState {
    /// Shared with the writer thread, so a checkpoint is just a refcount bump.
    pub session: Arc<AppSession>,
    pub model: Model,
    pub token_usage: TokenUsage,
    /// What the session has billed so far: the restored total plus every turn
    /// since. Kept running, because re-deriving it from the counters would
    /// re-price history at today's rates. `None` while nothing was priced.
    pub cost: Option<f64>,
    /// The same running total for turns a subscription covered. Never folded
    /// into `cost`, which is money the user owes.
    pub subscription_cost: Option<f64>,
    pub context_size: u32,
    pub mode: Mode,
    /// The mode the agent was last handed. A toggle only reaches it on the next
    /// message, so while this trails `mode` the status bar shows the pending
    /// transition rather than claiming a switch that has not happened.
    pub applied_mode: Mode,
    /// The model spec that went with it, so a selection the mode toggle swapped
    /// in draws as a transition for exactly as long as the mode does.
    pub applied_model: String,
    pub plan: PlanState,
    pub warnings: Vec<String>,
    pub thinking: ThinkingConfig,
    pub thinking_explicit: bool,
    pub fast: bool,
    pub system_prompt_profile_name: String,
    pub system_prompt_profile: Option<Arc<SystemPromptProfile>>,
    pub system_prompt_profile_override: bool,
    pub goal: GoalHandle,
    /// Disengaged until the App restores the session's own, which needs the
    /// decision log.
    pub autopilot: AutopilotHandle,
    pub turn: OpenTurn,
}

const PLAN_FILE_MISSING_WARNING: &str = "Plan file was deleted \u{2014} started a new plan";

impl SessionState {
    pub fn from_session(
        mut session: AppSession,
        fallback_model: &Model,
        storage: &StateDir,
        model_policy: &ModelPolicy,
        default_mode: Mode,
    ) -> Self {
        let mut model = model_policy
            .allows(&session.model)
            .then(|| Model::from_spec(&session.model))
            .transpose()
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                session.model = fallback_model.spec();
                fallback_model.clone()
            });
        // Apply the provider's per-model adjustments (e.g. ZAI's glm-5.2
        // thinking support, or Aperture's routed-provider inheritance) so a
        // resumed session matches one started fresh.
        if let Err(e) = adjust_model(&mut model, Timeouts::default()) {
            tracing::warn!(model = %model.id, error = %e, "failed to adjust resumed model");
        }

        // A session that never chose opens in `ui.default_mode`. Plan unless
        // configured otherwise, so the agent has to be asked before it may
        // touch the workspace.
        let mode = session.meta.mode.map_or(default_mode, Into::into);
        let applied_mode = session.meta.execution_mode.map_or(mode, Into::into);

        let mut warnings = Vec::new();

        let mut plan = match &session.meta.plan_target {
            Some(StoredPlanTarget::LocalPath { path }) if Path::new(path).exists() => {
                if session.meta.plan_written {
                    PlanState::Ready(PathBuf::from(path))
                } else {
                    PlanState::Drafting(PathBuf::from(path))
                }
            }
            Some(StoredPlanTarget::LocalPath { .. }) => {
                warnings.push(PLAN_FILE_MISSING_WARNING.into());
                PlanState::None
            }
            None => match &session.meta.plan_path {
                Some(path) if Path::new(path).exists() => {
                    if session.meta.plan_written {
                        PlanState::Ready(PathBuf::from(path))
                    } else {
                        PlanState::Drafting(PathBuf::from(path))
                    }
                }
                Some(_) => {
                    warnings.push(PLAN_FILE_MISSING_WARNING.into());
                    PlanState::None
                }
                None => PlanState::None,
            },
        };

        if (mode == Mode::Plan || applied_mode == Mode::Plan)
            && let Err(error) = plan.allocate_path(storage, Path::new(&session.cwd))
        {
            tracing::warn!(cwd = %session.cwd, %error, "restored plan mode has no plan file");
            warnings.push(error);
        }

        let fast = session.meta.fast && model.supports_fast();
        let token_usage = session.token_usage;
        let spend = settle_session(&token_usage, session.usage_by_model_mut(), &model, fast);
        let context_size = session.meta.context_size;
        session.meta.activity = Some(recover_session_activity(&session));
        let goal = GoalHandle::from_meta(&session.meta);

        let applied_model = model.spec();

        Self {
            // Saved model may differ from the live one (updated, removed, etc).
            // Reconcile so the UI badge and agent always see the truth.
            // A session that never set a level falls back to the one last
            // chosen anywhere, which is what carries `/thinking` across a
            // restart. `always_thinking` is stamped into the meta before this
            // runs, so config still wins.
            thinking: session
                .meta
                .thinking
                .clone()
                .or_else(|| Prefs::shared(storage).thinking(&model.spec()))
                .map(Into::into)
                .filter(|_| model.supports_thinking())
                .unwrap_or_default(),
            thinking_explicit: session.meta.thinking.is_some(),
            fast,
            system_prompt_profile_name: BUILTIN_PROFILE_NAME.to_owned(),
            system_prompt_profile: None,
            system_prompt_profile_override: false,
            goal,
            autopilot: AutopilotHandle::default(),
            turn: OpenTurn::default(),
            session: Arc::new(session),
            model,
            token_usage,
            cost: spend.billed,
            subscription_cost: spend.subscription,
            context_size,
            mode,
            applied_mode,
            applied_model,
            plan,
            warnings,
        }
    }

    pub fn session_mut(&mut self) -> &mut AppSession {
        Arc::make_mut(&mut self.session)
    }

    pub fn update_model(&mut self, model: &Model) {
        if !model.supports_thinking() {
            self.thinking = ThinkingConfig::Off;
        }
        if !model.supports_fast() {
            self.fast = false;
        }
        self.session_mut().set_model(model.spec());
        self.model = model.clone();
    }
}

impl From<Mode> for StoredMode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Build => StoredMode::Build,
            Mode::Plan => StoredMode::Plan,
        }
    }
}

impl From<StoredMode> for Mode {
    fn from(mode: StoredMode) -> Self {
        match mode {
            StoredMode::Build => Self::Build,
            StoredMode::Plan => Self::Plan,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{test_model, test_pricing};
    #[cfg(unix)]
    use caudra_agent::session::choice::PLAN_UNAVAILABLE;
    use caudra_providers::{
        Billing, ContentBlock, FastPricing, HistoryItem, ImageMediaType, ImageSource, Message,
        ModelPricing, Role, ThinkingSupport,
    };
    #[cfg(unix)]
    use caudra_storage::projects::project_subdir;
    use caudra_storage::sessions::SessionActivity;
    use caudra_storage::thinking::StoredThinking;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use std::collections::HashMap;
    #[cfg(unix)]
    use std::fs::{self, DirBuilder, Permissions};
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use test_case::test_case;

    const RECORDED_COST: f64 = 0.42;
    /// A round million, so a per-million rate reads straight off the bill.
    const MILLION_INPUT: TokenUsage = TokenUsage {
        input: 1_000_000,
        output: 0,
        cache_creation: 0,
        cache_read: 0,
        reasoning: 0,
    };
    /// [`MILLION_INPUT`] at `test_pricing`'s standard input rate.
    const LIST_PRICE: f64 = 3.0;
    /// Twice the standard rate, so a resume that ignores `fast` bills half.
    const FAST_INPUT_RATE: f64 = 6.0;
    const UNRESOLVABLE_MODEL: &str = "a-model-no-table-has-ever-heard-of";
    const FAST_FLAG_LOST: &str = "the model has fast pricing, so the flag must survive as stored";
    const IMAGE_DATA: &str = "iVBORw0KGgo=";
    const MODE_DEFAULT: &str = "a session opens in the default mode unless it stored a choice";
    const PLAN_PATH_FOLLOWS_MODE: &str = "only a session opening in plan needs a plan file";
    const LEVEL_LOST: &str = "the level last chosen must survive into a session that has none";
    const STORED_LEVEL_LOST: &str = "a level the session stored outranks the remembered one";
    const LEVEL_KEPT: &str = "a model that cannot reason must not be sent a level";
    const FIXTURE_REASONS: &str = "the fixture must be a model that cannot reason";
    const BOUND_PLAN_FILE: &str = "bound-plan.md";
    const BOUND_PLAN_TEXT: &str = "# Bound plan";
    #[cfg(unix)]
    const STATE_DIR: &str = "state";
    #[cfg(unix)]
    const WORKSPACE_DIR: &str = "workspace";
    #[cfg(unix)]
    const OWNER_ONLY_MODE: u32 = 0o700;
    #[cfg(unix)]
    const GROUP_WRITABLE_MODE: u32 = 0o775;
    #[cfg(unix)]
    const PLAN_OUTSIDE_STATE: &str = "the plan must live in the project's state directory";
    #[cfg(unix)]
    const PLAN_INSIDE_PROJECT: &str = "nothing may be written into the project for the plan";

    fn resumed(session: AppSession, model: &Model) -> SessionState {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        SessionState::from_session(
            session,
            model,
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        )
    }

    /// An old session: counters, no per-model breakdown.
    fn session_with_counters() -> AppSession {
        let mut session = AppSession::new("test-model", "/tmp");
        session.token_usage = MILLION_INPUT;
        session
    }

    fn make_plan_session(mode: Option<StoredMode>, plan_path: Option<String>) -> AppSession {
        let mut session = AppSession::new("test-model", "/tmp");
        session.meta.mode = mode;
        session.meta.plan_path = plan_path;
        session
    }

    #[test_case(StoredMode::Plan, Some(StoredMode::Build), Mode::Build; "pending_plan")]
    #[test_case(StoredMode::Build, Some(StoredMode::Plan), Mode::Plan; "pending_build")]
    #[test_case(StoredMode::Plan, None, Mode::Plan; "legacy_plan")]
    #[test_case(StoredMode::Build, None, Mode::Build; "legacy_build")]
    fn restoration_keeps_selected_and_execution_modes_separate(
        selected: StoredMode,
        execution: Option<StoredMode>,
        expected_execution: Mode,
    ) {
        let mut session = make_plan_session(Some(selected), None);
        session.meta.execution_mode = execution;

        let state = resumed(session, &test_model());

        assert_eq!(state.mode, Mode::from(selected));
        assert_eq!(state.applied_mode, expected_execution);
        assert_eq!(
            state.plan.path().is_some(),
            selected == StoredMode::Plan || expected_execution == Mode::Plan
        );
    }

    /// A resumed session opens on the bill it ran up, not on its counters
    /// re-priced with whatever model is selected now. The model that recorded
    /// this one prices to nothing, so only the recorded cost can answer.
    #[test]
    fn resumed_session_opens_on_the_cost_its_turns_recorded() {
        let mut session = session_with_counters();
        session.add_model_usage(
            UNRESOLVABLE_MODEL,
            LedgerPurpose::Chat,
            session
                .token_usage
                .billed(Some(RECORDED_COST), Billing::Api),
        );
        let state = resumed(session, &test_model());
        assert_eq!(state.cost, Some(RECORDED_COST));
    }

    /// Fast pricing only counts where the provider can ask for the tier, so a
    /// fast-rate test has to build on one that can.
    fn fast_priced_model() -> Model {
        Model {
            pricing: ModelPricing {
                fast: Some(FastPricing::derived(FAST_INPUT_RATE, test_pricing().output)),
                ..test_pricing()
            },
            ..test_model()
        }
    }

    /// Older sessions kept counters only, and those are priced with the
    /// session's own `fast` flag. A hardcoded `false` would open a resumed
    /// fast session on half its bill.
    ///
    /// Priced through [`settle_session`] rather than a resumed session,
    /// because resuming adjusts the model against its provider, which sets the
    /// payer rather than the rates. That would make the column the price lands
    /// in depend on how the machine running the test happens to be logged in.
    #[test_case(false => Some(LIST_PRICE)      ; "standard_rates")]
    #[test_case(true  => Some(FAST_INPUT_RATE) ; "fast_rates")]
    fn counters_without_a_breakdown_price_at_the_session_rate(fast: bool) -> Option<f64> {
        settle_session(
            &MILLION_INPUT,
            &mut HashMap::new(),
            &fast_priced_model(),
            fast,
        )
        .billed
    }

    /// The flag those rates are chosen with is the session's own, clamped to
    /// what the model supports.
    #[test_case(false ; "standard")]
    #[test_case(true  ; "fast")]
    fn resume_keeps_the_stored_fast_flag(fast: bool) {
        let mut session = session_with_counters();
        session.meta.fast = fast;

        let state = resumed(session, &fast_priced_model());

        assert_eq!(state.fast, fast, "{FAST_FLAG_LOST}");
    }

    #[test]
    fn plan_mode_without_path_allocates_path() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let session = make_plan_session(Some(StoredMode::Plan), None);
        let state = SessionState::from_session(
            session,
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );
        assert_eq!(state.mode, Mode::Plan);
        assert!(state.plan.path().is_some(), "plan path should be allocated");
    }

    /// A project state directory an older build left group-writable refuses
    /// the plan. The session must say why rather than bind a plan inside the
    /// project, where the plan tool would blame the checkout.
    #[cfg(unix)]
    #[test_case(OWNER_ONLY_MODE, true ; "owner_only_state")]
    #[test_case(GROUP_WRITABLE_MODE, false ; "group_writable_state")]
    fn plan_mode_binds_a_plan_only_in_the_state_dir(project_mode: u32, allowed: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join(STATE_DIR);
        let cwd = tmp.path().join(WORKSPACE_DIR);
        let project = state.join(project_subdir(&cwd));
        DirBuilder::new()
            .recursive(true)
            .mode(OWNER_ONLY_MODE)
            .create(&project)
            .unwrap();
        fs::create_dir(&cwd).unwrap();
        fs::set_permissions(&project, Permissions::from_mode(project_mode)).unwrap();
        let mut session = make_plan_session(Some(StoredMode::Plan), None);
        session.cwd = cwd.to_string_lossy().into_owned();

        let state_view = SessionState::from_session(
            session,
            &test_model(),
            &StateDir::from_path(state),
            &ModelPolicy::default(),
            Mode::Plan,
        );

        if allowed {
            let path = state_view
                .plan
                .path()
                .expect("plan path should be allocated");
            assert!(path.starts_with(&project), "{PLAN_OUTSIDE_STATE}");
            assert!(state_view.warnings.is_empty());
        } else {
            assert_eq!(state_view.plan, PlanState::None);
            assert_eq!(state_view.warnings.len(), 1);
            assert!(state_view.warnings[0].starts_with(PLAN_UNAVAILABLE));
        }
        assert_eq!(
            fs::read_dir(&cwd).unwrap().count(),
            0,
            "{PLAN_INSIDE_PROJECT}"
        );
    }

    #[test]
    fn plan_mode_with_missing_file_allocates_new_path_and_warns() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let session =
            make_plan_session(Some(StoredMode::Plan), Some("/nonexistent/plan.md".into()));
        let state = SessionState::from_session(
            session,
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );
        assert_eq!(state.mode, Mode::Plan);
        let path = state.plan.path().expect("plan path should be allocated");
        assert_ne!(path, Path::new("/nonexistent/plan.md"));
        assert_eq!(state.warnings.len(), 1);
        assert_eq!(state.warnings[0], PLAN_FILE_MISSING_WARNING);
    }

    #[test]
    fn plan_mode_with_existing_file_preserves_path() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let plan_file = tmp.path().join("existing-plan.md");
        std::fs::write(&plan_file, "# Plan").unwrap();
        let session = make_plan_session(
            Some(StoredMode::Plan),
            Some(plan_file.to_string_lossy().into_owned()),
        );
        let state = SessionState::from_session(
            session,
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );
        assert_eq!(state.mode, Mode::Plan);
        assert_eq!(state.plan.path(), Some(plan_file.as_path()));
    }

    #[test]
    fn disallowed_restored_model_uses_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let fallback = test_model();
        let mut session = make_plan_session(Some(StoredMode::Build), None);
        session.model = "openai/gpt-5".into();
        let raw: caudra_config::RawConfig = serde_json::from_value(serde_json::json!({
            "provider": {"allowed_models": [fallback.spec()]}
        }))
        .unwrap();
        let policy = raw.into_config(false).unwrap().provider.model_policy;

        let state = SessionState::from_session(session, &fallback, &storage, &policy, Mode::Plan);

        assert_eq!(state.model.spec(), fallback.spec());
        assert_eq!(state.session.model, fallback.spec());
    }

    /// A session keeps its plan through Implement, so one saved in Build
    /// comes back bound to the same plan, drafting or ready as stored.
    #[test_case(false; "drafting")]
    #[test_case(true; "ready")]
    fn a_build_session_restores_its_plan(written: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let path = tmp.path().join(BOUND_PLAN_FILE);
        std::fs::write(&path, BOUND_PLAN_TEXT).unwrap();
        let mut session = make_plan_session(Some(StoredMode::Build), None);
        session.meta.plan_target = Some(StoredPlanTarget::LocalPath {
            path: path.to_string_lossy().into_owned(),
        });
        session.meta.plan_written = written;
        let expected = if written {
            PlanState::Ready(path)
        } else {
            PlanState::Drafting(path)
        };

        let state = SessionState::from_session(
            session,
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );

        assert_eq!(state.mode, Mode::Build);
        assert_eq!(state.plan, expected);
        assert!(state.warnings.is_empty());
    }

    #[test]
    fn build_mode_does_not_allocate_path() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let session = make_plan_session(Some(StoredMode::Build), None);
        let state = SessionState::from_session(
            session,
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );
        assert_eq!(state.mode, Mode::Build);
        assert!(state.plan.path().is_none());
    }

    /// A session that never chose opens in the configured default, so plan
    /// keeps the agent from touching the workspace until asked. One that did
    /// choose keeps its choice whatever the default, which is what makes
    /// resuming mid-implementation land back in build.
    #[test_case(None, Mode::Plan, Mode::Plan ; "unchosen_opens_in_plan")]
    #[test_case(None, Mode::Build, Mode::Build ; "unchosen_opens_in_build")]
    #[test_case(Some(StoredMode::Plan), Mode::Build, Mode::Plan ; "stored_plan_beats_build_default")]
    #[test_case(Some(StoredMode::Build), Mode::Plan, Mode::Build ; "stored_build_beats_plan_default")]
    fn a_session_opens_in_the_default_mode_unless_it_chose_otherwise(
        stored: Option<StoredMode>,
        default_mode: Mode,
        expected: Mode,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let state = SessionState::from_session(
            make_plan_session(stored, None),
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            default_mode,
        );
        assert_eq!(state.mode, expected, "{MODE_DEFAULT}");
        assert_eq!(
            state.plan.path().is_some(),
            expected == Mode::Plan,
            "{PLAN_PATH_FOLLOWS_MODE}"
        );
    }

    /// `/thinking` has to outlive the session it was typed in, so a session
    /// that never set a level takes the one last chosen for its model.
    #[test]
    fn a_session_without_a_level_takes_the_one_last_chosen() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        caudra_storage::thinking::persist(
            &storage,
            &test_model().spec(),
            &StoredThinking::Adaptive,
        );

        let state = SessionState::from_session(
            AppSession::new("test-model", "/tmp"),
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );

        assert_eq!(state.thinking, ThinkingConfig::Adaptive, "{LEVEL_LOST}");
    }

    /// `always_thinking` is stamped into the meta before a session is restored,
    /// so a stored level has to beat the remembered one or config would lose.
    #[test]
    fn a_stored_level_beats_the_remembered_one() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        caudra_storage::thinking::persist(
            &storage,
            &test_model().spec(),
            &StoredThinking::Adaptive,
        );
        let mut session = AppSession::new("test-model", "/tmp");
        session.meta.thinking = Some(StoredThinking::Off);

        let state = SessionState::from_session(
            session,
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );

        assert_eq!(state.thinking, ThinkingConfig::Off, "{STORED_LEVEL_LOST}");
    }

    /// The remembered level outlives the session it was chosen in, so it can
    /// still reach a model that cannot reason at all.
    #[test]
    fn a_remembered_level_a_model_cannot_honor_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        caudra_storage::thinking::persist(
            &storage,
            &test_model().spec(),
            &StoredThinking::Adaptive,
        );
        let model = Model {
            thinking_override: Some(ThinkingSupport::No),
            ..test_model()
        };
        assert!(!model.supports_thinking(), "{FIXTURE_REASONS}");

        let state = SessionState::from_session(
            AppSession::new("test-model", "/tmp"),
            &model,
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );

        assert_eq!(state.thinking, ThinkingConfig::default(), "{LEVEL_KEPT}");
    }

    #[test]
    fn from_session_applies_provider_adjust_model() {
        // SAFETY: this test runs single-threaded; no other thread reads the env.
        unsafe { std::env::set_var("APERTURE_HOST", "https://example.com") };
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let mut session = AppSession::new("aperture/zai/glm-5.2", "/tmp");
        session.meta.thinking = Some(StoredThinking::Adaptive);
        let state = SessionState::from_session(
            session,
            &test_model(),
            &storage,
            &ModelPolicy::default(),
            Mode::Plan,
        );
        assert!(
            state.model.supports_thinking(),
            "resumed aperture/zai/glm-5.2 should inherit thinking support from adjust_model",
        );
        assert_eq!(
            state.thinking,
            ThinkingConfig::Adaptive,
            "resumed thinking config should be preserved when the model supports it",
        );
    }

    /// An answer split around a tool call arrives as several text blocks.
    fn split_answer() -> Message {
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text {
                    text: "before the tool".into(),
                },
                ContentBlock::Text {
                    text: "after the tool".into(),
                },
            ],
            ..Default::default()
        }
    }

    fn two_turn_history() -> Vec<HistoryItem> {
        crate::history_items(&[
            Message::user_with_images(
                "look at this".into(),
                vec![ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))],
            ),
            split_answer(),
            Message::observation("a file changed on disk".into()),
            Message::user("and again".into()),
            split_answer(),
        ])
    }

    #[test_case(0; "zero_legacy_turns")]
    #[test_case(97; "legacy_done_count_is_not_activity")]
    fn resume_recovers_incomplete_activity_without_reusing_legacy_turns(legacy: u64) {
        let mut session = AppSession::new("test-model", "/tmp");
        session.replace_messages(two_turn_history());
        session.meta.turns = legacy;
        session.meta.activity = None;

        let state = resumed(session, &test_model());
        let activity = state.session.meta.activity.as_ref().unwrap();

        assert_eq!(activity.user_exchanges, 2);
        assert_eq!(activity.main_model_turns, 0);
        assert_eq!(activity.subagent_model_turns, 0);
        assert!(!activity.complete);
        assert_eq!(state.session.meta.turns, legacy);
    }

    #[test_case(0, true; "exact_zero_is_not_missing")]
    #[test_case(97, true; "exact_lifetime_outlives_history")]
    #[test_case(97, false; "recovered_baseline_remains_incomplete")]
    fn resume_preserves_existing_activity(stored: u64, complete: bool) {
        let mut session = AppSession::new("test-model", "/tmp");
        session.replace_messages(two_turn_history());
        let mut activity = SessionActivity::new();
        activity.user_exchanges = stored;
        activity.main_model_turns = stored;
        activity.subagent_model_turns = stored;
        activity.complete = complete;
        session.meta.activity = Some(activity.clone());

        let state = resumed(session, &test_model());

        assert_eq!(state.session.meta.activity.as_ref(), Some(&activity));
    }
}
