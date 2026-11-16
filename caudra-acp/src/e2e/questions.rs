//! The agent's own `question` and `request_secret` tools in a session a client that announced
//! `caudra/nativeQuestions` started: asked as `_caudra/question`, put off, shared with a client
//! without the flag, and clarified with a side question.

use std::sync::Arc;

use agent_client_protocol_schema::v1::ErrorCode;
use caudra_agent::StoredSession;
use caudra_agent::secrets::{SecretScope, SecretValue};
use caudra_agent::tools::native::question::QuestionTool;
use caudra_agent::tools::native::secret::{RequestSecretTool, SecretReply, saved};
use caudra_agent::tools::test_support::NamedMock;
use caudra_agent::tools::{QUESTION_TOOL_NAME, REQUEST_SECRET_TOOL_NAME};
use caudra_agent::types::{QUESTION_DEFERRED_REPLY, QuestionReply};
use caudra_providers::Message;
use caudra_storage::StateDir;
use serde_json::{Value, json};
use test_case::test_case;

use super::methods::SESSION_LIST;
use super::{Client, Host, Models, Reply, Script, is_response, isolated, params};
use crate::AcpParams;
use crate::asks::{CLIENT_NATIVE_QUESTIONS, NATIVE_QUESTION};
use crate::btw::{BTW_ASK, BTW_ENDED, BTW_STARTED};
use crate::elicitation::DISMISSED;
use crate::outbound::REQUEST_RESOLVED_METHOD;
use crate::server::CONNECTION_BUDGET_BYTES;
use crate::structured::CAPABILITY as STRUCTURED_OUTPUT;
use crate::test_support::SELECTED_SPEC;

const PROJECT: &str = "asking";
const PROMPT: &str = "pick the region";
const REPLY: &str = "deploying to eu";
const CALL_ID: &str = "call-question";
const SECRET_CALL_ID: &str = "call-secret";
const REGION: &str = "Which region should the deploy use?";
const HEADER: &str = "Region";
const EU: &str = "eu";
const US: &str = "us";
const NOTE: &str = "canary hosts first";
const SECRET_NAME: &str = "DEPLOY_TOKEN";
const SECRET_CANARY: &str = "secret-canary-0451";
const ELICITATION: &str = "elicitation/create";
const PERMISSION: &str = "session/request_permission";
const ALLOW_ONCE: &str = "allow_once";
const DEFERRABLE: &str = "deferrable";
const DEFERRED: &str = "deferred";
const SIDE_QUESTION: &str = "what does eu cost?";
const SIDE_ANSWER: &str = "about the same as us";
const FORM: &str = "About: 1/1 · Region Which region should the deploy use? (single answer)";
const SECRET_LEAKED: &str = "the secret must reach only the vault";
const ASKED_ONCE: &str = "the first client to respond settles the question, once";

/// [`params`] whose sessions have the agent's own question tools.
fn asking(models: &Models) -> AcpParams {
    let mut params = params(SELECTED_SPEC, models);
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd, stored| {
        let runtime = resolve(cwd, stored)?;
        runtime
            .registry
            .register(Arc::new(QuestionTool), NamedMock::source())
            .map_err(|error| error.to_string())?;
        runtime
            .registry
            .register(Arc::new(RequestSecretTool), NamedMock::source())
            .map_err(|error| error.to_string())?;
        Ok(runtime)
    });
    params
}

fn host() -> Host {
    Host::start_with(CONNECTION_BUDGET_BYTES, asking)
}

fn capabilities(native_questions: bool) -> Value {
    json!({
        "elicitation": {"form": {}},
        "_meta": {STRUCTURED_OUTPUT: 1, CLIENT_NATIVE_QUESTIONS: native_questions},
    })
}

fn region() -> Value {
    json!({"questions": [{
        "question": REGION,
        "header": HEADER,
        "options": [{"label": EU, "description": ""}, {"label": US, "description": ""}],
    }]})
}

fn ask_region(script: &Script) {
    script.reply(Reply::Call {
        id: CALL_ID,
        name: QUESTION_TOOL_NAME,
        input: region(),
    });
}

/// Every frame up to the first request for `method`, approving each call on the way.
fn until_asked(client: &mut Client, method: &str) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = client.next();
        if frame["method"] == PERMISSION {
            client.answer(&frame, ALLOW_ONCE);
        }
        let asked = frame["method"] == method;
        frames.push(frame);
        if asked {
            return frames;
        }
    }
}

fn respond(client: &mut Client, ask: &Value, result: Value) {
    client.send(&json!({"jsonrpc": "2.0", "id": ask["id"], "result": result}));
}

fn native_reply(reply: &str) -> Value {
    json!({"reply": reply})
}

fn picked(label: &str) -> Value {
    native_reply(
        &QuestionReply {
            answers: Some(vec![vec![label.into()]]),
            note: String::new(),
        }
        .encode(),
    )
}

/// What the model read last, as text a test can search.
fn read(messages: &[Message]) -> String {
    format!("{messages:?}")
}

/// A client that renders `_caudra/question` is asked the agent's own question that way, takes
/// its note to the agent, and is never sent the form a client without the flag is.
#[test_case(true, NATIVE_QUESTION ; "a_flagged_client")]
#[test_case(false, ELICITATION ; "a_client_without_the_flag")]
fn a_client_is_asked_the_agents_question_its_own_way(native_questions: bool, method: &str) {
    isolated(|| {
        let host = host();
        let mut client = host.connect_as(&capabilities(native_questions));
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        ask_region(&script);
        let id = client.prompt(&sid, PROMPT);
        let frames = until_asked(&mut client, method);
        script.reply(Reply::Text(REPLY));
        let ask = frames.last().unwrap();
        let answer = match native_questions {
            true => native_reply(
                &QuestionReply {
                    answers: Some(vec![vec![EU.into()]]),
                    note: NOTE.into(),
                }
                .encode(),
            ),
            false => json!({"action": "accept", "content": {"q1": EU}}),
        };
        respond(&mut client, ask, answer);
        let ended = client.until_response(id);
        let told = read(&script.last_sent());
        host.shutdown();

        let unasked = match native_questions {
            true => ELICITATION,
            false => NATIVE_QUESTION,
        };
        assert!(
            frames.iter().all(|frame| frame["method"] != unasked),
            "{frames:#?}"
        );
        if native_questions {
            assert_eq!(ask["params"]["question"]["call_id"], CALL_ID);
        }
        assert!(told.contains(&format!("{HEADER}: {EU}")), "{told}");
        assert_eq!(told.contains(NOTE), native_questions, "{told}");
        assert!(is_response(ended.last().unwrap(), id));
    });
}

/// A question the user puts off returns at once as a question ID, and is asked again under
/// the same call, now deferred.
#[test]
fn a_question_put_off_is_asked_again_under_its_call() {
    isolated(|| {
        let host = host();
        let mut client = host.connect_as(&capabilities(true));
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        ask_region(&script);
        let id = client.prompt(&sid, PROMPT);
        let first = until_asked(&mut client, NATIVE_QUESTION).pop().unwrap();
        script.reply(Reply::Text(REPLY));
        respond(&mut client, &first, native_reply(QUESTION_DEFERRED_REPLY));
        let mut frames = client.until(|frame| frame["method"] == NATIVE_QUESTION);
        let again = frames.pop().unwrap();
        frames.extend(client.until_response(id));
        let told = read(&script.last_sent());
        respond(&mut client, &again, picked(US));
        host.shutdown();

        assert_eq!(first["params"]["question"]["delivery"]["kind"], DEFERRABLE);
        assert_eq!(again["params"]["question"]["delivery"]["kind"], DEFERRED);
        assert_eq!(again["params"]["question"]["call_id"], CALL_ID);
        assert!(!told.contains(&format!("{HEADER}: {EU}")), "{told}");
        assert!(told.contains(DEFERRED), "{told}");
    });
}

/// How the client without the flag meets the question it shares with a flagged client.
enum Shared {
    /// It refuses `_caudra/question` as an unknown method, and the flagged client answers.
    Refused,
    /// It answers after the flagged client did.
    AnsweredLate,
    /// It answers first, and the flagged client after.
    AnsweredFirst,
}

/// A client without the flag attached to a flagged client's session is sent the same
/// `_caudra/question`. Its refusal settles nothing, and the first answer from either client
/// settles it once: the other is told it is resolved, and its late answer reaches nobody.
#[test_case(Shared::Refused, EU, US ; "a_refusal_leaves_it_to_the_flagged_client")]
#[test_case(Shared::AnsweredLate, EU, US ; "the_flagged_client_answers_first")]
#[test_case(Shared::AnsweredFirst, US, EU ; "the_plain_client_answers_first")]
fn a_question_shared_with_a_client_without_the_flag_is_settled_once(
    shared: Shared,
    settled: &str,
    unsettled: &str,
) {
    isolated(|| {
        let host = host();
        let mut flagged = host.connect_as(&capabilities(true));
        let mut plain = host.connect_as(&json!({"elicitation": {"form": {}}}));
        let (cwd, script) = flagged.project(PROJECT);
        let (sid, _) = flagged.open(&cwd);
        plain.load(&sid, &cwd);
        ask_region(&script);
        let id = flagged.prompt(&sid, PROMPT);
        let asked = until_asked(&mut flagged, NATIVE_QUESTION).pop().unwrap();
        let also_asked = until_asked(&mut plain, NATIVE_QUESTION).pop().unwrap();
        script.reply(Reply::Text(REPLY));
        let resolved = |frame: &Value| frame["method"] == REQUEST_RESOLVED_METHOD;
        match shared {
            Shared::Refused => {
                plain.send(&json!({
                    "jsonrpc": "2.0",
                    "id": also_asked["id"],
                    "error": {"code": i32::from(ErrorCode::MethodNotFound), "message": NATIVE_QUESTION},
                }));
                let listed = plain.request(SESSION_LIST, json!({}));
                plain.until_response(listed);
                respond(&mut flagged, &asked, picked(EU));
            }
            Shared::AnsweredLate => {
                respond(&mut flagged, &asked, picked(EU));
                plain.until(resolved);
                respond(&mut plain, &also_asked, picked(US));
            }
            Shared::AnsweredFirst => {
                respond(&mut plain, &also_asked, picked(US));
                flagged.until(resolved);
                respond(&mut flagged, &asked, picked(EU));
            }
        }
        flagged.until_response(id);
        let told = read(&script.last_sent());
        host.shutdown();

        assert_eq!(also_asked["params"], asked["params"]);
        let answered = |label: &str| format!("{HEADER}: {label}");
        assert_eq!(
            told.matches(&answered(settled)).count(),
            1,
            "{ASKED_ONCE}: {told}"
        );
        assert!(!told.contains(&answered(unsettled)), "{ASKED_ONCE}: {told}");
        assert!(!told.contains(DISMISSED), "{ASKED_ONCE}: {told}");
    });
}

/// A secret typed into the native card lands in the vault, and no client, the model, or the
/// stored conversation ever reads it.
#[test]
fn a_secret_asked_natively_reaches_only_the_vault() {
    isolated(|| {
        let host = host();
        let mut client = host.connect_as(&capabilities(true));
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        script.reply(Reply::Call {
            id: SECRET_CALL_ID,
            name: REQUEST_SECRET_TOOL_NAME,
            input: json!({"name": SECRET_NAME, "label": SECRET_NAME, "reason": PROMPT}),
        });
        let id = client.prompt(&sid, PROMPT);
        let asked = until_asked(&mut client, NATIVE_QUESTION).pop().unwrap();
        script.reply(Reply::Text(REPLY));
        let reply = SecretReply::Save {
            value: SecretValue::new(SECRET_CANARY.into()),
            scope: SecretScope::Session,
        };
        respond(&mut client, &asked, native_reply(&reply.encode()));
        let mut frames = client.until_response(id);
        let told = read(&script.last_sent());
        let mut observer = host.connect_as(&capabilities(true));
        frames.extend(observer.load(&sid, &cwd));
        let id = sid.as_str().unwrap().parse().unwrap();
        let kept = StoredSession::load(id, &StateDir::resolve().unwrap()).unwrap();
        let kept = format!("{:?}", kept.messages());
        host.shutdown();

        let shown = serde_json::to_string(&frames).unwrap();
        assert!(!shown.contains(SECRET_CANARY), "{SECRET_LEAKED}: {shown}");
        assert!(!told.contains(SECRET_CANARY), "{SECRET_LEAKED}: {told}");
        assert!(told.contains(&saved(SECRET_NAME)), "{told}");
        assert!(!kept.contains(SECRET_CANARY), "{SECRET_LEAKED}");
    });
}

/// A side question about a question form reads the form as the client shows it, in a thread
/// of its own.
#[test]
fn a_side_question_about_a_form_reads_the_form() {
    isolated(|| {
        let host = host();
        let mut client = host.connect_as(&capabilities(true));
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        script.reply(Reply::Text(SIDE_ANSWER));
        let ask = client.request(
            BTW_ASK,
            json!({"sessionId": sid, "question": SIDE_QUESTION, "clarify": {"context": FORM}}),
        );
        let mut frames = client.until_response(ask);
        if !frames.iter().any(|frame| frame["method"] == BTW_ENDED) {
            frames.extend(client.until(|frame| frame["method"] == BTW_ENDED));
        }
        let told = read(&script.last_sent());
        host.shutdown();

        let started = frames
            .iter()
            .find(|frame| frame["method"] == BTW_STARTED)
            .unwrap();
        assert_eq!(started["params"]["clarifying"], true, "{started}");
        assert!(told.contains(FORM), "{told}");
        assert!(told.contains(SIDE_QUESTION), "{told}");
    });
}
