use std::path::PathBuf as PsPathBuf;

use crate::permissions::PluginRuleStore;
use crate::session::prompt_submit::testing::RecordingSubmit;

const PS_PLUGIN: &str = "notes";
const PS_REQUEST: &str = "when is the release?";
const PS_CONTEXT: &str = "The release is on Friday.";
const PS_PROJECT: &str = "/project";
const PS_CONTEXT_HEADER: &str = "Context the `notes` plugin attached to this message:";

#[derive(Clone, Copy, Debug)]
enum PsRun {
    Subagent,
    PeerWake,
    Automatic,
    Inactive,
}

fn ps_agent<'h>(
    history: &'h mut History,
    provider: MockProvider,
    hook: Arc<RecordingSubmit>,
) -> (Agent<'h>, flume::Receiver<Envelope>) {
    let (mut agent, events) = make_agent(provider, history);
    agent.config.generate_titles = false;
    let plugins = Arc::new(PluginRuleStore::default());
    plugins.set_prompt_submit(hook);
    agent.permissions = Arc::new(PermissionManager::new_nonpersistent(
        PermissionsConfig::default(),
        PsPathBuf::from(PS_PROJECT),
        plugins,
    ));
    (agent, events)
}

fn ps_input(message: &str) -> AgentInput {
    AgentInput {
        message: message.into(),
        ..default_input()
    }
}

fn ps_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(Message::first_text_content)
        .map(str::to_owned)
        .collect()
}

#[test]
fn plugin_context_follows_the_users_message() {
    smol::block_on(async {
        let provider = MockProvider::new(vec![text_response(StopReason::EndTurn)]);
        let captured = Arc::clone(&provider.captured_messages);
        let systems = Arc::clone(&provider.captured_system);
        let hook = Arc::new(RecordingSubmit::attaching(PS_PLUGIN, PS_CONTEXT));
        let mut history = History::new(Vec::new());
        let (mut agent, _events) = ps_agent(&mut history, provider, Arc::clone(&hook));
        let session = SessionRef::generate();
        agent.session_id = Some(session.clone());

        agent.run(ps_input(PS_REQUEST)).await.unwrap();

        let requests = captured.lock().unwrap();
        let texts = ps_texts(&requests[0]);
        let asked = texts.iter().position(|text| text == PS_REQUEST).unwrap();
        let attached = texts
            .iter()
            .position(|text| text.contains(PS_CONTEXT_HEADER))
            .unwrap();
        assert!(asked < attached, "{texts:?}");
        assert!(texts[attached].contains(PS_CONTEXT));
        assert!(!systems.lock().unwrap()[0].contains(PS_CONTEXT));
        assert_eq!(
            hook.prompts(),
            [SubmittedPrompt {
                text: PS_REQUEST.into(),
                queued: false,
                model: agent.model.spec(),
                mode: AgentMode::Build.name(),
                audience: ToolAudience::MAIN.name(),
                session_id: Some(session.as_str().to_owned()),
                dir: Some(PsPathBuf::from(PS_PROJECT)),
            }]
        );
    });
}

#[test]
fn plugin_context_stays_in_history_hidden_from_the_transcript() {
    smol::block_on(async {
        let provider = MockProvider::new(vec![text_response(StopReason::EndTurn)]);
        let hook = Arc::new(RecordingSubmit::attaching(PS_PLUGIN, PS_CONTEXT));
        let mut history = History::new(Vec::new());
        let (mut agent, _events) = ps_agent(&mut history, provider, hook);

        agent.run(ps_input(PS_REQUEST)).await.unwrap();
        drop(agent);

        let attached = history
            .as_slice()
            .iter()
            .find(|message| {
                message
                    .first_text_content()
                    .is_some_and(|text| text.contains(PS_CONTEXT))
            })
            .unwrap();
        assert_eq!(attached.display_text.as_deref(), Some(""));
    });
}

#[test_case(PsRun::Subagent ; "subagent")]
#[test_case(PsRun::PeerWake ; "peer_wake")]
#[test_case(PsRun::Automatic ; "automatic_input")]
#[test_case(PsRun::Inactive ; "no_hook_registered")]
fn only_what_the_user_wrote_reaches_the_hook(run: PsRun) {
    smol::block_on(async {
        let provider = MockProvider::new(vec![text_response(StopReason::EndTurn)]);
        let captured = Arc::clone(&provider.captured_messages);
        let hook = Arc::new(RecordingSubmit {
            inactive: matches!(run, PsRun::Inactive),
            ..RecordingSubmit::attaching(PS_PLUGIN, PS_CONTEXT)
        });
        let mut history = History::new(Vec::new());
        let (mut agent, _events) = ps_agent(&mut history, provider, Arc::clone(&hook));

        match run {
            PsRun::Subagent => {
                agent.audience = ToolAudience::GENERAL_SUB;
                agent.run(ps_input(PS_REQUEST)).await
            }
            PsRun::PeerWake => agent.run_peer_wake(ps_input(PS_REQUEST)).await,
            PsRun::Automatic => agent.run(ps_input("")).await,
            PsRun::Inactive => agent.run(ps_input(PS_REQUEST)).await,
        }
        .unwrap();

        assert!(hook.prompts().is_empty());
        let requests = captured.lock().unwrap();
        assert!(
            requests
                .iter()
                .flat_map(|request| ps_texts(request))
                .all(|text| !text.contains(PS_CONTEXT))
        );
    });
}
