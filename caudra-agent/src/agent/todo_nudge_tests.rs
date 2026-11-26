use crate::prompt::TODO_NUDGE_OPEN;
use tempfile::TempDir as TnTempDir;

const TN_ANSWER: &str = "The flag is in, documented and tested.";
const TN_PATHS: [&str; 3] = ["src/a.rs", "src/b.rs", "docs/flag.md"];
const TN_THRESHOLD: f64 = 0.85;
const TN_CONFIDENT: f64 = 0.99;
const TN_UNSURE: f64 = 0.5;
const TN_TIMEOUT_MS: u64 = 30_000;
const TN_ONE_REMINDER: &str =
    "a request gets one todo-list reminder, after the edit that reaches the count";
const TN_NO_REMINDER: &str = "an ineligible run must not remind the agent about a todo list";
const TN_NO_EXTRA_REQUEST: &str = "a final answer must never gain a request of its own";
const TN_ONE_DECISION: &str = "the request is judged once, at turn start";

fn tn_agent<'h>(
    history: &'h mut History,
    provider: MockProvider,
) -> (Agent<'h>, flume::Receiver<Envelope>) {
    let (mut agent, events) = make_agent(provider, history);
    agent.config.generate_titles = false;
    agent.tools = json!([{"name": FILE_EDIT_TOOL_NAME, "input_schema": {"type": "object"}}]);
    agent.local_tools = Arc::new(HashMap::from([(
        FILE_EDIT_TOOL_NAME.to_owned(),
        audited_local_tool(ToolEffect::Isolated, |_, _| {
            Box::pin(async { Ok(TEST_TOOL_RESULT.into()) })
        }),
    )]));
    install_todo_tool(&agent);
    (agent, events)
}

/// `count` edits spread across files, then the final answer.
fn tn_edits(count: usize) -> Vec<StreamResponse> {
    TN_PATHS
        .iter()
        .cycle()
        .take(count)
        .map(|path| tool_use_response(FILE_EDIT_TOOL_NAME, json!({ "filePath": path })))
        .chain([answer(TN_ANSWER)])
        .collect()
}

fn tn_reminders(request: &[Message]) -> usize {
    request
        .iter()
        .filter(|message| {
            message
                .first_text_content()
                .is_some_and(|text| text.starts_with(TODO_NUDGE_OPEN))
        })
        .count()
}

fn tn_requests(captured: &Mutex<Vec<Vec<Message>>>) -> Vec<usize> {
    captured
        .lock()
        .unwrap()
        .iter()
        .map(|request| tn_reminders(request))
        .collect()
}

fn tn_enable(
    agent: &Agent<'_>,
    directory: &TnTempDir,
    mode: FeatureMode,
    probability: f64,
) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut config = DecisionsConfig {
        endpoint: Some(DecisionEndpoint::new(
            DecisionProtocol::TypeSafe.as_str(),
            DecisionProtocol::TypeSafe,
            DECISION_BASE_URL.parse().unwrap(),
        )),
        log: true,
        timeout_ms: TN_TIMEOUT_MS,
        features: DecisionFeatures::OFF,
        ..DecisionsConfig::default()
    };
    config.features.todo_nudge = mode;
    config.thresholds.todo_nudge = TN_THRESHOLD;
    agent.permissions.set_decisions(Some(
        Decisions::with_engine(
            config,
            &StateDir::from_path(directory.path().into()),
            FeatureEngine {
                probability,
                confidence: 1.0,
                fail: false,
                calls: Arc::clone(&calls),
            },
        )
        .unwrap(),
    ));
    calls
}

#[test]
fn the_todo_reminder_follows_the_edit_that_reaches_the_count_once() {
    smol::block_on(async {
        let provider = MockProvider::new(tn_edits(4));
        let captured = Arc::clone(&provider.captured_messages);
        let mut history = History::new(Vec::new());
        let (mut agent, _events) = tn_agent(&mut history, provider);

        assert_eq!(
            agent.run(default_input()).await.unwrap(),
            DoneReason::EndTurn
        );
        assert_eq!(agent.response_text(), Some(TN_ANSWER));
        drop(agent);

        assert_eq!(tn_requests(&captured), [0, 0, 0, 1, 1], "{TN_ONE_REMINDER}");
        let last = captured.lock().unwrap()[3].last().cloned().unwrap();
        assert!(
            last.first_text_content()
                .unwrap()
                .starts_with(TODO_NUDGE_OPEN)
        );
        assert_eq!(captured.lock().unwrap().len(), 5, "{TN_NO_EXTRA_REQUEST}");
    });
}

#[test_case(None, AgentMode::Build, |agent| agent.root_tool_use_id = Some(RECALL_ROOT.into()) ; "subagent_run")]
#[test_case(None, AgentMode::Build, |agent| agent.tool_filter = ToolFilter::All.excluding(&[TODOWRITE_TOOL_NAME]) ; "todo_tool_unavailable")]
#[test_case(None, AgentMode::ReadOnly, |_| {} ; "read_only")]
#[test_case(None, AgentMode::Build, |agent| { agent.config.todo_nudge_edits = 0; agent.config.todo_nudge_rounds = 0 } ; "both_counts_off")]
#[test_case(Some(mixed_todos()), AgentMode::Build, |_| {} ; "an_open_list_carried_over")]
fn the_todo_reminder_stays_out(
    todos: Option<Vec<TodoItem>>,
    mode: AgentMode,
    adjust: fn(&mut Agent<'_>),
) {
    smol::block_on(async {
        let provider = MockProvider::new(tn_edits(4));
        let captured = Arc::clone(&provider.captured_messages);
        let mut history = History::new(Vec::new()).with_todos(todos);
        let (mut agent, _events) = tn_agent(&mut history, provider);
        agent.config.todo_reminder = false;
        adjust(&mut agent);

        agent
            .run(AgentInput {
                mode,
                ..default_input()
            })
            .await
            .unwrap();
        drop(agent);

        assert!(
            tn_requests(&captured).iter().all(|count| *count == 0),
            "{TN_NO_REMINDER}"
        );
    });
}

#[test_case(FeatureMode::Advise, TN_CONFIDENT => (vec![0, 1], vec![NoteOutcome::Acted]) ; "advice_lets_one_edit_call_for_a_list")]
#[test_case(FeatureMode::Advise, TN_UNSURE => (vec![0, 0], vec![]) ; "an_unsure_answer_keeps_the_count")]
#[test_case(FeatureMode::Shadow, TN_CONFIDENT => (vec![0, 0], vec![NoteOutcome::Shadow]) ; "shadow_only_records")]
fn the_engine_may_lower_the_edit_count(
    mode: FeatureMode,
    probability: f64,
) -> (Vec<usize>, Vec<NoteOutcome>) {
    smol::block_on(async {
        let directory = tempdir();
        let provider = MockProvider::new(tn_edits(1));
        let captured = Arc::clone(&provider.captured_messages);
        let mut history = History::new(Vec::new());
        let (mut agent, events) = tn_agent(&mut history, provider);
        let calls = tn_enable(&agent, &directory, mode, probability);

        agent.run(default_input()).await.unwrap();
        drop(agent);

        assert_eq!(calls.load(Ordering::Relaxed), 1, "{TN_ONE_DECISION}");
        let notes = decision_notes(&events);
        for note in &notes {
            assert_eq!(note.feature, DecisionFeature::TodoNudge);
            assert!(note.summary.ends_with(&format!("{TODO_NUDGE_LOWERED} ({probability:.2})")));
        }
        (
            tn_requests(&captured),
            notes.into_iter().map(|note| note.outcome).collect(),
        )
    })
}

#[test_case(|_| {} => 1 ; "an_eligible_round")]
#[test_case(|agent| agent.plan_saved = true => 0 ; "after_the_plan_was_saved")]
#[test_case(|agent| agent.cancel = cancelled_token() => 0 ; "a_cancelled_turn")]
fn the_todo_reminder_checks_the_run_at_each_round(adjust: fn(&mut Agent<'_>)) -> usize {
    smol::block_on(async {
        let mut history = History::new(Vec::new());
        let (mut agent, _events) = tn_agent(&mut history, MockProvider::new(tn_edits(3)));
        let counts = (agent.config.todo_nudge_edits, agent.config.todo_nudge_rounds);
        agent.config.todo_nudge_edits = 0;
        agent.config.todo_nudge_rounds = 0;
        agent.run(default_input()).await.unwrap();
        (agent.config.todo_nudge_edits, agent.config.todo_nudge_rounds) = counts;
        adjust(&mut agent);

        agent.remind_todo_list();
        tn_reminders(agent.history.as_slice())
    })
}

/// A steering hint that goes in with the edit reaching the count keeps the
/// step to itself, and the todo-list reminder follows the next round.
#[test]
fn the_todo_reminder_waits_a_round_behind_another_hint() {
    smol::block_on(async {
        let project = tempdir();
        let cwd = std::fs::canonicalize(project.path())
            .unwrap()
            .display()
            .to_string();
        let mut responses = tn_edits(4);
        responses[2] = tool_use_response(
            FILE_EDIT_TOOL_NAME,
            json!({ "filePath": format!("{cwd}/{}", TN_PATHS[2]) }),
        );
        let provider = MockProvider::new(responses);
        let captured = Arc::clone(&provider.captured_messages);
        let mut history = History::new(Vec::new());
        let (mut agent, _events) = tn_agent(&mut history, provider);
        agent.permissions.set_project(project.path());
        agent.task_environment = agent.task_environment.clone().set(CWD_VAR, cwd);

        agent.run(default_input()).await.unwrap();
        let hints = agent
            .history
            .as_slice()
            .iter()
            .filter(|message| message.steering.is_some())
            .count();
        drop(agent);

        assert_eq!(hints, 1);
        assert_eq!(tn_requests(&captured), [0, 0, 0, 0, 1], "{TN_ONE_REMINDER}");
    });
}

/// Work counted before a restore still counts after it, and a reminder the
/// restored transcript holds is not sent again.
#[test]
fn a_restored_session_reaches_the_same_count() {
    smol::block_on(async {
        let mut history = History::new(Vec::new());
        let (mut agent, _events) = tn_agent(&mut history, MockProvider::new(tn_edits(2)));
        agent.run(default_input()).await.unwrap();
        drop(agent);

        for expected in [vec![0, 1, 1], vec![1, 1, 1]] {
            let mut restored = History::restored(history.transcript_items()).unwrap();
            let provider = MockProvider::new(tn_edits(2));
            let captured = Arc::clone(&provider.captured_messages);
            let (mut agent, _events) = tn_agent(&mut restored, provider);
            agent
                .run(AgentInput {
                    message: String::new(),
                    resume: true,
                    ..default_input()
                })
                .await
                .unwrap();
            drop(agent);
            history = restored;

            assert_eq!(tn_requests(&captured), expected, "{TN_ONE_REMINDER}");
        }
    });
}
