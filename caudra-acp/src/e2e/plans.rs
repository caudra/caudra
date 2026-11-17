//! A plan the main agent finished in Plan waits for the user, as the TUI's Plan complete form
//! does, until a prompt, a switch out of Plan, a rewind or an implementation moves the session
//! on; `_caudra/session/implementPlan` implements it in the session or in a fresh one.

use std::sync::{Arc, Mutex};

use caudra_agent::AgentMode;
use caudra_agent::session::control::{ForkedSession, HostImplemented};
use caudra_agent::tools::ToolEffect;
use caudra_agent::tools::native::plan::{IMPLEMENT_PLAN_PREFIX, NAME as PLAN_TOOL, PlanTool};
use caudra_agent::tools::test_support::NamedMock;
use caudra_providers::Message;
use caudra_storage::StateDir;
use caudra_storage::id::{MessageId, SessionId as CaudraSessionId};
use caudra_terminal_host::status::{BlockKind, PaneState};
use flume::Receiver;
use serde_json::{Value, json};
use smol::future;
use tempfile::TempDir;
use test_case::test_case;

use super::{
    Client, Host, Models, Reply, Script, isolated, methods, params, prompt_params, update_kind,
    updates,
};
use crate::AcpParams;
use crate::activity::{ActivityChange, ActivitySink};
use crate::dispatch::SESSION_SET_MODE;
use crate::errors::{DATA_KIND, NO_PLAN_KIND};
use crate::implement::SESSION_IMPLEMENT_PLAN;
use crate::lifecycle::STOP_WITHIN;
use crate::locked;
use crate::methods::{MODE_BUILD, MODE_PLAN};
use crate::native::{HostLua, HostPlanHandoff, Resolving};
use crate::server::{AcpHost, CONNECTION_BUDGET_BYTES, Discovery};
use crate::test_support::{FRAME_TIMEOUT, SELECTED_SPEC};

const PROJECT: &str = "planning";
const PROMPT: &str = "plan the rename";
const AGAIN: &str = "and the tests too";
const REPLY: &str = "planned";
const IMPLEMENTED: &str = "implemented";
const PLAN_TEXT: &str = "1. Rename foo to bar.";
const PLAN_CALL: &str = "plan-call";
const ALLOW_ONCE: &str = "allow_once";
const WARNING: &str = "the plan's images stayed behind";
const INVALID_REQUEST: i64 = -32600;
const PLAN_WAITS: PaneState = PaneState::Blocked(Some(BlockKind::Plan));
const NOT_WAITING: &str = "the plan no longer waits once the session moved on";
const NOT_IMPLEMENTED: &str = "the run that implements the plan opens on its header and the plan";

/// Records each plan handed to a fresh session and answers `started` for it.
struct Implements {
    started: CaudraSessionId,
    handoffs: Arc<Mutex<Vec<HostPlanHandoff>>>,
}

impl HostLua for Implements {
    fn click(&self, _: u64, _: usize) -> Resolving<bool> {
        Box::pin(future::ready(Ok(false)))
    }

    fn adopt_fork(&self, _: ForkedSession) -> Resolving<CaudraSessionId> {
        Box::pin(future::ready(Err(String::new())))
    }

    fn implement(&self, handoff: HostPlanHandoff) -> Resolving<HostImplemented> {
        locked(&self.handoffs).push(handoff);
        Box::pin(future::ready(Ok(HostImplemented {
            session: self.started,
            warning: Some(WARNING.into()),
        })))
    }
}

/// [`params`] whose sessions write plans, and start fresh ones through `lua`.
fn planning(models: &Models, lua: Option<Arc<Implements>>) -> AcpParams {
    let mut params = params(SELECTED_SPEC, models);
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd, stored| {
        let mut runtime = resolve(cwd, stored)?;
        runtime
            .registry
            .register_audited(
                Arc::new(PlanTool),
                NamedMock::source(),
                ToolEffect::Mutating,
            )
            .map_err(|error| error.to_string())?;
        runtime.host_lua = lua.clone().map(|lua| lua as Arc<dyn HostLua>);
        Ok(runtime)
    });
    params
}

/// A host telling the returned receiver what each session does.
fn host(lua: Option<Arc<Implements>>) -> (Host, Receiver<PaneState>) {
    let (told, states) = flume::unbounded();
    let sink: ActivitySink = Arc::new(move |change| {
        if let ActivityChange::Doing(doing) = change {
            let _ = told.send(doing.state);
        }
    });
    let models = Models::default();
    let host = AcpHost::start(
        planning(&models, lua),
        StateDir::resolve().unwrap(),
        Discovery::Off,
        CONNECTION_BUDGET_BYTES,
        STOP_WITHIN,
        Some(sink),
    );
    let host = Host {
        host,
        models,
        projects: Arc::new(TempDir::new().unwrap()),
    };
    (host, states)
}

/// Every state told up to and including `wanted`.
fn until_state(states: &Receiver<PaneState>, wanted: &PaneState) -> Vec<PaneState> {
    let mut seen = Vec::new();
    loop {
        let state = states
            .recv_timeout(FRAME_TIMEOUT)
            .unwrap_or_else(|_| panic!("never told {wanted:?}, only {seen:?}"));
        let done = state == *wanted;
        seen.push(state);
        if done {
            return seen;
        }
    }
}

fn set_mode(client: &mut Client, sid: &Value, mode: &str) -> Vec<Value> {
    let id = client.request(SESSION_SET_MODE, json!({"sessionId": sid, "modeId": mode}));
    client.until_response(id)
}

/// A session in Plan whose agent finished its plan in a prompt sent as `message`, once the
/// host tells it waits for the user.
fn plan_written(
    client: &mut Client,
    states: &Receiver<PaneState>,
    message: &MessageId,
) -> (Value, Script) {
    let (cwd, script) = client.project(PROJECT);
    let (sid, _) = client.open(&cwd);
    set_mode(client, &sid, MODE_PLAN);
    script.reply(Reply::Call {
        id: PLAN_CALL,
        name: PLAN_TOOL,
        input: json!({"action": "write", "content": PLAN_TEXT}),
    });
    script.reply(Reply::Text(REPLY));
    let mut prompt = prompt_params(&sid, PROMPT);
    prompt["_meta"] = json!({"caudra": {"messageId": message.to_string()}});
    let id = client.request(methods::SESSION_PROMPT, prompt);
    client.turn(id, ALLOW_ONCE);
    until_state(states, &PLAN_WAITS);
    (sid, script)
}

fn implement(client: &mut Client, sid: &Value, clear_context: bool) -> Vec<Value> {
    let id = client.request(
        SESSION_IMPLEMENT_PLAN,
        json!({"sessionId": sid, "clearContext": clear_context}),
    );
    client.until_response(id)
}

fn switched_to_build(frames: &[Value]) -> bool {
    frames.iter().any(|frame| {
        update_kind(frame) == Some(updates::CURRENT_MODE)
            && frame["params"]["update"]["currentModeId"] == MODE_BUILD
    })
}

fn said(messages: &[Message]) -> String {
    format!("{messages:?}")
}

/// A plan the agent finished in Plan waits for the user once the run ends, and the next prompt
/// moves the session on.
#[test]
fn a_finished_plan_waits_until_the_next_prompt() {
    isolated(|| {
        let (host, states) = host(None);
        let mut client = host.connect();
        let (sid, script) = plan_written(&mut client, &states, &MessageId::generate());

        script.reply(Reply::Text(REPLY));
        let again = client.prompt(&sid, AGAIN);
        client.until_response(again);
        let after = until_state(&states, &PaneState::Idle);
        host.shutdown();

        assert!(!after.contains(&PLAN_WAITS), "{NOT_WAITING}: {after:?}");
    });
}

/// A switch out of Plan, or a rewind past the prompt that wrote it, settles the plan.
#[test_case(false ; "switch_to_build")]
#[test_case(true ; "rewind")]
fn moving_the_session_on_settles_its_plan(rewinds: bool) {
    isolated(|| {
        let (host, states) = host(None);
        let mut client = host.connect();
        let message = MessageId::generate();
        let (sid, _script) = plan_written(&mut client, &states, &message);

        if rewinds {
            let rewind = client.request(
                methods::SESSION_REWIND,
                json!({"sessionId": sid, "messageId": message.to_string()}),
            );
            client.until_response(rewind);
        } else {
            set_mode(&mut client, &sid, MODE_BUILD);
        }
        let after = until_state(&states, &PaneState::Idle);
        host.shutdown();

        assert_eq!(after.last(), Some(&PaneState::Idle), "{NOT_WAITING}");
    });
}

/// Implementing the plan in the session switches it to Build and runs the plan there, opening
/// on the header the TUI's form sends.
#[test]
fn implementing_a_plan_runs_it_in_build_in_the_session() {
    isolated(|| {
        let (host, states) = host(None);
        let mut client = host.connect();
        let (sid, script) = plan_written(&mut client, &states, &MessageId::generate());

        script.reply(Reply::Text(IMPLEMENTED));
        let frames = implement(&mut client, &sid, false);
        script.requested();
        let sent = said(&script.last_sent());
        let after = until_state(&states, &PaneState::Idle);
        host.shutdown();

        assert_eq!(frames.last().unwrap()["result"], json!({}));
        assert!(switched_to_build(&frames), "{frames:?}");
        assert!(
            sent.contains(IMPLEMENT_PLAN_PREFIX) && sent.contains(PLAN_TEXT),
            "{NOT_IMPLEMENTED}: {sent}"
        );
        assert!(!after.contains(&PLAN_WAITS), "{NOT_WAITING}: {after:?}");
    });
}

/// Clearing the context hands the plan to a fresh session the host starts, answers it and its
/// warning, and leaves this session in Build with the plan settled.
#[test]
fn implementing_a_plan_with_a_clear_context_starts_a_fresh_session() {
    isolated(|| {
        let lua = Arc::new(Implements {
            started: CaudraSessionId::generate(),
            handoffs: Arc::default(),
        });
        let (host, states) = host(Some(Arc::clone(&lua)));
        let mut client = host.connect();
        let (sid, _script) = plan_written(&mut client, &states, &MessageId::generate());

        let frames = implement(&mut client, &sid, true);
        let after = until_state(&states, &PaneState::Idle);
        host.shutdown();

        assert_eq!(
            frames.last().unwrap()["result"],
            json!({"sessionId": lua.started.to_string(), "warning": WARNING})
        );
        assert!(switched_to_build(&frames), "{frames:?}");
        let handoffs = locked(&lua.handoffs);
        let [handoff] = handoffs.as_slice() else {
            panic!("one plan is handed over, not {}", handoffs.len());
        };
        assert_eq!(handoff.input.mode, AgentMode::Build);
        assert!(
            handoff.input.message.contains(IMPLEMENT_PLAN_PREFIX)
                && handoff.input.message.contains(PLAN_TEXT),
            "{NOT_IMPLEMENTED}: {}",
            handoff.input.message
        );
        assert_eq!(after.last(), Some(&PaneState::Idle), "{NOT_WAITING}");
    });
}

/// A session with no finished plan waiting refuses to implement one, saying why.
#[test]
fn a_session_without_a_finished_plan_refuses_to_implement_one() {
    isolated(|| {
        let (host, _states) = host(None);
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);

        let refused = implement(&mut client, &sid, false).pop().unwrap();
        host.shutdown();

        assert_eq!(refused["error"]["code"], INVALID_REQUEST, "{refused}");
        assert_eq!(
            refused["error"]["data"][DATA_KIND], NO_PLAN_KIND,
            "{refused}"
        );
    });
}

/// A fresh session the host refuses to start leaves the session in Plan with its plan waiting,
/// so the plan can still be implemented in it.
#[test]
fn a_refused_fresh_session_leaves_the_plan_waiting_in_plan() {
    isolated(|| {
        let (host, states) = host(None);
        let mut client = host.connect();
        let (sid, script) = plan_written(&mut client, &states, &MessageId::generate());

        let refused = implement(&mut client, &sid, true);
        script.reply(Reply::Text(IMPLEMENTED));
        let implemented = implement(&mut client, &sid, false);
        script.requested();
        let sent = said(&script.last_sent());
        host.shutdown();

        assert!(
            refused.last().unwrap()["error"].is_object() && !switched_to_build(&refused),
            "{refused:?}"
        );
        assert_eq!(implemented.last().unwrap()["result"], json!({}));
        assert!(sent.contains(PLAN_TEXT), "{NOT_IMPLEMENTED}: {sent}");
    });
}
