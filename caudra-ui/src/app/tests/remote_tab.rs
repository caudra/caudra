//! A tab whose session another process runs, which reads it through a native channel as the
//! host's own tab reads it in place.

use std::time::Duration;

use caudra_acp::Open;
use caudra_agent::context::ContextKey;
use caudra_agent::prompt::profile::SystemPromptProfile;
use caudra_agent::session::query::SessionQuery;
use caudra_agent::{AgentConfig, McpConfigErrors};
use smol::{Timer, future};

use super::*;
use crate::agent::AgentHandles;
use crate::test_host::{Tab, opener_on, remote_opener, serving_host};

const COUNTED_WITHIN: Duration = Duration::from_secs(60);

const SECTION_DIVERGED: &str = "a remote tab must show each section the host's tab shows";
const SHARED_LOCALLY: &str = "a remote tab must ask its host what the host's runtime reads";
const READ_DIVERGED: &str = "a remote tab must read what the host's tab reads";
const CONTEXT_NEVER_LANDED: &str = "the host's tab never counted its context";
const UNASKED: &str = "a remote tab must ask its host for each read it follows";
const EDIT_GUESSED: &str = "a remote tab must not note an edit to a profile it cannot read, over the prompt its host bound";
const REQUEST_ID: &str = "no-such-request";
const PROFILE: &str = "review";

/// What a tab shows of its session from the handles it attached.
fn sections(app: &App) -> String {
    let history = app
        .shared_history
        .as_ref()
        .map(|history| history.load_full());
    format!(
        "{:?}",
        (
            &app.session_selection,
            history
                .as_ref()
                .map(|history| (&history.messages, history.rewrite_generation)),
            app.effective_model_slot
                .as_ref()
                .map(|slot| slot.load().model.spec()),
        )
    )
}

fn context_counted(handles: &AgentHandles) -> bool {
    smol::block_on(future::or(
        async {
            while handles.context_store.latest(&ContextKey::Main).is_none() {
                future::yield_now().await;
            }
            true
        },
        async {
            Timer::after(COUNTED_WITHIN).await;
            false
        },
    ))
}

#[test]
fn a_remote_tab_shows_and_reads_what_the_hosts_tab_does() {
    let mut app = test_app();
    let mut tab = Tab::new(&app.storage, &app, Arc::new(PendingProvider));
    let host = serving_host(app.storage.clone(), test_model());
    tab.opener = opener_on(&host);
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut local = tab.open_app(&app, config.clone());
    local.attach_app(&mut app);
    let mode_locally = local.execution_mode.load_full();
    let session = app.state.session.id;
    let publication = smol::block_on(host.publisher().publish(session, AgentMode::Build)).unwrap();
    let mut remote_app = test_app();
    let mut remote = AgentHandles::attach(
        &remote_opener(&host),
        Open::Running { session },
        tab.params(&remote_app, config, Arc::default()),
        McpConfigErrors::new(PathBuf::new()),
    )
    .unwrap();
    let mode_remotely = remote.execution_mode.load_full();
    remote.attach_app(&mut remote_app);
    let counted = context_counted(&local);

    let _ = remote_app.poll_main_context();
    remote_app.follow_session(SessionQuery::RequestPrefix(None));
    remote_app.follow_session(SessionQuery::PendingRequest(REQUEST_ID.into()));
    let asked = remote_app.take_pending_answers();
    let asks = asked.len();
    for landing in asked {
        smol::block_on(landing)(&mut remote_app);
    }
    let read_locally = app.session_context(ContextKey::Main);
    let read_remotely = remote_app.session_context(ContextKey::Main);
    let bound_locally = app.main_prompt().map(|prompt| prompt.system.clone());
    let bound_remotely = remote_app.main_prompt().map(|prompt| prompt.system.clone());
    remote_app.state.system_prompt_profile = Some(Arc::new(SystemPromptProfile::builtin(
        PROFILE,
        PROFILE,
        String::new(),
        PROFILE,
    )));
    remote_app.execute_system_prompt();
    let shared = (
        remote_app.runtime_in_process,
        remote_app.context_store.is_some(),
        remote_app.subagent_history.is_some(),
        remote_app.btw_prompt.is_some(),
        remote_app.tools_preview_source.is_some(),
    );
    let (shown_locally, shown_remotely) = (sections(&app), sections(&remote_app));
    remote.close();
    drop(publication);
    local.close();

    assert!(counted, "{CONTEXT_NEVER_LANDED}");
    assert_eq!(shown_remotely, shown_locally, "{SECTION_DIVERGED}");
    assert_eq!(mode_remotely, mode_locally, "{SECTION_DIVERGED}");
    assert_eq!(
        shared,
        (false, false, false, false, false),
        "{SHARED_LOCALLY}"
    );
    assert!(read_locally.is_some(), "{CONTEXT_NEVER_LANDED}");
    assert_eq!(read_remotely, read_locally, "{READ_DIVERGED}");
    assert_eq!(asks, 3, "{UNASKED}");
    assert!(bound_locally.is_some(), "{CONTEXT_NEVER_LANDED}");
    assert_eq!(bound_remotely, bound_locally, "{READ_DIVERGED}");
    assert!(!remote_app.system_prompt_modal.edited(), "{EDIT_GUESSED}");
}
