use caudra_agent::session::control::{AgentCommand, QueuedMessage, RunControl};
use caudra_agent::{AgentEvent, Envelope};
use crossterm::event::KeyCode;
use test_case::test_case;

use super::{Hosted, PASS_DEADLINE, attach, drive_passes_while, with_loop};
use crate::app::Msg;
use crate::components::{Action, Status, key};

const PROMPT: &str = "Keep this run open until stopped";
const NOT_RUNNING: &str = "an attachment must restore its host's active run";
const REPLAYED: &str = "an attachment must not replay a finished run";
const WRONG_RUN: &str = "the remote tab must stop the run its host started";

fn hear(hosted: &mut Hosted, wanted: impl Fn(&AgentEvent) -> bool) -> Envelope {
    loop {
        let mut envelope = hosted.handles.agent_rx.recv_timeout(PASS_DEADLINE).unwrap();
        hosted.app.follow_runs(&mut envelope);
        let reached = wanted(&envelope.event);
        let _ = hosted.app.update(Msg::Agent(Box::new(envelope.clone())));
        if reached {
            return envelope;
        }
    }
}

fn start(hosted: &mut Hosted) -> u64 {
    let starts = hosted.handles.run_publisher.subscribe();
    let input = hosted.app.build_agent_input(&QueuedMessage {
        text: PROMPT.into(),
        images: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    });
    hosted.handles.queue.prompt(input).unwrap();
    let mut run = hear(hosted, |event| {
        matches!(event, AgentEvent::QueueItemConsumed { .. })
    });
    assert_eq!(
        starts.recv_timeout(PASS_DEADLINE).unwrap().run_id,
        run.run_id
    );
    hosted.app.follow_runs(&mut run);
    assert_eq!(hosted.app.status, Status::Streaming);
    run.run_id
}

#[test_case(false; "plain_attach")]
#[test_case(true; "resync_mid_run")]
fn a_plain_attach_restores_the_running_run_and_escape_stops_it(resync: bool) {
    let mut hosted = Hosted::start();
    let started = (!resync).then(|| start(&mut hosted));
    let address = hosted.address();
    with_loop(Some(hosted.attacher()), None, |event_loop| {
        attach(event_loop, &address);
        let run = started.unwrap_or_else(|| {
            let starts = event_loop.sessions[1].handles.run_publisher.subscribe();
            let run = start(&mut hosted);
            assert_eq!(starts.recv_timeout(PASS_DEADLINE).unwrap().run_id, run);
            let runtime = &mut event_loop.sessions[1];
            let snapshot = runtime.handles.events.snapshot();
            let actions = runtime.app.reload_after_cut(&snapshot);
            event_loop.dispatch(1, actions);
            run
        });
        assert_eq!(
            event_loop.sessions[1].app.status,
            Status::Streaming,
            "{NOT_RUNNING}"
        );
        assert_eq!(event_loop.sessions[1].app.run_id, run, "{WRONG_RUN}");
        assert!(
            event_loop.sessions[1]
                .app
                .update(Msg::Key(key(KeyCode::Esc)))
                .is_empty()
        );
        let actions = event_loop.sessions[1]
            .app
            .update(Msg::Key(key(KeyCode::Esc)));
        assert!(matches!(actions.as_slice(), [Action::CancelAgent { run_id }] if *run_id == run));
        event_loop.dispatch(1, actions);
        let stopped = hear(&mut hosted, |event| {
            matches!(event, AgentEvent::Done { .. })
        });
        assert_eq!(stopped.run_id, run, "{WRONG_RUN}");
        drive_passes_while(event_loop, |event_loop| {
            event_loop.sessions[1].app.status != Status::Idle
        });
        assert_eq!(event_loop.sessions[1].app.status, Status::Idle);
    });
    hosted.stop();
}

#[test_case(false; "initial_attachment")]
#[test_case(true; "reopened_attachment")]
fn an_attachment_to_a_finished_run_stays_idle(reopen: bool) {
    let mut hosted = Hosted::start();
    let run = start(&mut hosted);
    hosted
        .handles
        .run_command(AgentCommand::Cancel { run_id: run })
        .unwrap();
    hear(&mut hosted, |event| {
        matches!(event, AgentEvent::Done { .. })
    });
    let address = hosted.address();
    with_loop(Some(hosted.attacher()), None, |event_loop| {
        attach(event_loop, &address);
        if reopen {
            event_loop.reopen(1);
            drive_passes_while(event_loop, |event_loop| event_loop.sessions[1].reattaching);
        }
        let app = &event_loop.sessions[1].app;
        assert_eq!(app.status, Status::Idle, "{REPLAYED}");
        assert_eq!(app.last_run_start, None, "{REPLAYED}");
    });
    hosted.stop();
}
