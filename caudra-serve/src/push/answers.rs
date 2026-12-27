use std::sync::Arc;

use caudra_agent::permissions::{PermissionManager, PermissionRequest, safe_preview_text};
use caudra_agent::types::{QuestionEvent, QuestionReply};
use caudra_agent::{AnswerBroker, SharedHistory};
use caudra_providers::{AssistantTextState, HistoryItemKind};
use caudra_storage::id::{ItemId, RequestId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::triggers::{Alert, shortened};

const PREVIEW: usize = 180;
const OPTIONS: usize = 4;
const ACTIONS: usize = 3;
const LABEL: usize = 36;
const REVIEW: &str = "Review on the computer";

pub struct MobileSession {
    pub permissions: Arc<PermissionManager>,
    pub answers: Arc<AnswerBroker>,
    pub question: Option<QuestionEvent>,
    pub history: SharedHistory,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Choice {
    AllowOnce { request: RequestId },
    Deny { request: RequestId },
    Option { request: String, index: usize },
}

#[derive(Serialize, Deserialize)]
pub(super) enum MobileRequest {
    Detail(Alert),
    Answer(Choice),
}

fn permission(request: &PermissionRequest) -> (String, String, bool) {
    let Some(targets) = request.notification_targets() else {
        return (REVIEW.into(), String::new(), false);
    };
    let command = request
        .input
        .as_object()
        .filter(|input| input.len() == 1)
        .and_then(|input| input.get("command")?.as_str())
        .map_or_else(|| request.input.to_string(), str::to_owned);
    let scope = Value::Array(targets).to_string();
    let complete = !command.trim().is_empty()
        && command.chars().count() <= PREVIEW
        && scope.chars().count() <= PREVIEW;
    (
        shortened(&command, PREVIEW),
        shortened(&scope, PREVIEW),
        complete,
    )
}

fn offers_options(ask: &QuestionEvent) -> bool {
    let [q] = ask.questions.as_slice() else {
        return false;
    };
    ask.source.is_none()
        && q.answer.is_choice()
        && !q.multiple
        && !q.question.trim().is_empty()
        && safe_preview_text(&q.question)
        && (1..=ACTIONS).contains(&q.options.len())
        && q.question.chars().count() <= PREVIEW
        && q.options.iter().take(OPTIONS).all(|o| {
            !o.label.trim().is_empty()
                && o.label.chars().count() <= LABEL
                && safe_preview_text(&o.label)
                && safe_preview_text(&o.description)
                && o.description.chars().count() <= PREVIEW
        })
}

impl MobileSession {
    /// Keep the pending request, history and permission checks in the owning process.
    pub fn dispatch(
        &self,
        request: Value,
        counts: impl FnOnce(ItemId) -> Option<(usize, usize, usize)>,
    ) -> Option<Value> {
        match serde_json::from_value(request).ok()? {
            MobileRequest::Detail(alert) => self.detail(alert, counts),
            MobileRequest::Answer(choice) => Some(Value::Bool(self.answer(choice))),
        }
    }

    pub(super) fn detail(
        &self,
        alert: Alert,
        counts: impl FnOnce(ItemId) -> Option<(usize, usize, usize)>,
    ) -> Option<Value> {
        match alert {
            Alert::Permission => {
                let (id, ask) = self.permissions.notification_request()?;
                let (command, scope, allow) = permission(&ask);
                let tool = ask.tool.to_string();
                let tool = if safe_preview_text(&tool) {
                    &tool
                } else {
                    REVIEW
                };
                Some(
                    json!({"permission": {"request": id, "tool": tool, "command": command, "scope": scope, "allow": allow, "structured": true}}),
                )
            }
            Alert::Question => {
                let ask = self.question.as_ref()?;
                let q = ask.questions.first()?;
                if q.answer.is_secret()
                    || !safe_preview_text(&q.question)
                    || q.options
                        .iter()
                        .any(|o| !safe_preview_text(&o.label) || !safe_preview_text(&o.description))
                {
                    return None;
                }
                let options: Vec<_> = q.options.iter().take(OPTIONS).map(|o| json!({"label": shortened(&o.label, LABEL), "description": shortened(&o.description, PREVIEW)})).collect();
                Some(
                    json!({"question": {"request": ask.request_id, "text": shortened(&q.question, PREVIEW), "options": options, "select": offers_options(ask)}}),
                )
            }
            Alert::Finished => {
                let history = self.history.load();
                let last = history.messages.last()?;
                let HistoryItemKind::AssistantText {
                    text,
                    state: AssistantTextState::Complete,
                    is_compaction_summary: false,
                    ..
                } = &last.kind
                else {
                    return None;
                };
                let mut finished = json!({"reply": shortened(text.lines().next()?, PREVIEW)});
                if let Some((files, added, removed)) = counts(last.id) {
                    finished["changes"] =
                        json!({"files": files, "added": added, "removed": removed});
                }
                Some(json!({"finished": finished}))
            }
            Alert::Plan
            | Alert::Secret
            | Alert::Provider
            | Alert::Quota
            | Alert::Failed
            | Alert::Review
            | Alert::Browser
            | Alert::Desktop
            | Alert::App => None,
        }
    }

    pub(super) fn answer(&self, choice: Choice) -> bool {
        match choice {
            Choice::AllowOnce { request } => {
                self.permissions
                    .notification_request()
                    .is_some_and(|(id, ask)| id == request && permission(&ask).2)
                    && self.permissions.answer_notification(request, true)
            }
            Choice::Deny { request } => self.permissions.answer_notification(request, false),
            Choice::Option { request, index } => {
                let Some(ask) = self
                    .question
                    .as_ref()
                    .filter(|q| q.request_id == request && offers_options(q))
                else {
                    return false;
                };
                let Some(option) = ask.questions[0]
                    .options
                    .get(index)
                    .filter(|_| index < OPTIONS)
                else {
                    return false;
                };
                let reply = QuestionReply {
                    answers: Some(vec![vec![option.label.clone()]]),
                    ..QuestionReply::default()
                };
                self.answers.answer(&request, reply.encode())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Barrier};
    use std::thread;

    use caudra_agent::AnswerBroker;
    use caudra_agent::permissions::{PermissionManager, PermissionRequest};
    use caudra_agent::session::SessionEvents;
    use caudra_agent::types::{AskedQuestion, QuestionEvent, QuestionOption};
    use caudra_config::ToolKey;
    use caudra_storage::id::SessionId;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{ACTIONS, Choice, MobileSession, OPTIONS, PREVIEW, offers_options, permission};
    use crate::push::ledger::Stamp;
    use crate::push::live::LIVE_BUDGET_BYTES;
    use crate::push::triggers::{Alert, payload};
    use caudra_storage::sessions::SessionName;

    fn question_session(question: AskedQuestion) -> MobileSession {
        MobileSession {
            answers: Arc::default(),
            permissions: Arc::new(PermissionManager::new_nonpersistent(
                Default::default(),
                Default::default(),
                Default::default(),
            )),
            history: Default::default(),
            question: Some(QuestionEvent {
                questions: vec![question],
                ..Default::default()
            }),
        }
    }

    #[test_case("界"; "three_byte_fields")]
    #[test_case("𐀀"; "four_byte_fields")]
    fn retains_four_options_before_dropping_detail(unit: &str) {
        let text = unit.repeat(PREVIEW);
        let phone = question_session(AskedQuestion {
            question: text.clone(),
            options: (0..OPTIONS)
                .map(|i| QuestionOption {
                    label: format!("{i}{unit}"),
                    description: text.clone(),
                })
                .collect(),
            ..Default::default()
        });
        let detail = phone.detail(Alert::Question, |_| None).unwrap();
        let bytes = payload(
            SessionId::generate(),
            "self",
            &SessionName::Title(text),
            Alert::Question,
            Some(&detail),
            &Stamp { seq: 1, at: 0 },
            false,
        )
        .unwrap();
        assert!(bytes.len() <= LIVE_BUDGET_BYTES);
        let sent: Value = serde_json::from_slice(&bytes).unwrap();
        let options = sent["question"]["options"].as_array().unwrap();
        assert_eq!(options.len(), OPTIONS);
        assert!(options.iter().all(|o| o.get("description").is_none()));
        assert_eq!(sent["question"]["select"], false);
    }

    fn shell_request() -> PermissionRequest {
        PermissionRequest::from_legacy(
            "call".into(),
            ToolKey::native("bash"),
            vec!["pwd".into()],
            json!({"command":"pwd"}),
            Path::new("/repo"),
            false,
        )
    }

    #[test_case("command")]
    #[test_case("scope")]
    #[test_case("tool")]
    #[test_case("target")]
    #[test_case("access")]
    #[test_case("attributes")]
    fn incomplete_permission_never_offers_allow(field: &str) {
        let mut request = shell_request();
        assert!(permission(&request).2);
        match field {
            "command" => request.input = json!({"command":"pw\nd"}),
            "scope" => request.scopes[0].push('\u{200b}'),
            "tool" => request.tool = ToolKey::native("ba\u{202e}sh"),
            "target" => request.resources[0].value.clear(),
            "access" => request.resources[0].access = None,
            "attributes" => {
                request.resources[0]
                    .attributes
                    .insert("workdir".into(), "\u{feff}/repo".into());
            }
            _ => unreachable!(),
        }
        assert!(!permission(&request).2);
    }

    #[test_case("question")]
    #[test_case("label")]
    #[test_case("description")]
    fn unsafe_question_is_neither_sent_nor_answerable(field: &str) {
        let mut q = AskedQuestion {
            question: "Where?".into(),
            options: vec![
                QuestionOption {
                    label: "Here".into(),
                    description: String::new()
                };
                ACTIONS
            ],
            ..Default::default()
        };
        match field {
            "question" => &mut q.question,
            "label" => &mut q.options[0].label,
            "description" => &mut q.options[0].description,
            _ => unreachable!(),
        }
        .push('\u{2067}');
        let phone = question_session(q);
        assert!(phone.detail(Alert::Question, |_| None).is_none());
        assert!(!offers_options(phone.question.as_ref().unwrap()));
    }

    #[test]
    fn a_plan_alert_never_answers_a_waiting_question() {
        let phone = question_session(AskedQuestion {
            question: "Where?".into(),
            options: vec![
                QuestionOption {
                    label: "Here".into(),
                    description: String::new()
                };
                ACTIONS
            ],
            ..Default::default()
        });
        assert!(offers_options(phone.question.as_ref().unwrap()));
        assert!(phone.detail(Alert::Plan, |_| None).is_none());
    }

    #[test_case('\u{061c}')]
    #[test_case('\u{200b}')]
    #[test_case('\u{200c}')]
    #[test_case('\u{200d}')]
    #[test_case('\u{200e}')]
    #[test_case('\u{200f}')]
    #[test_case('\u{202a}')]
    #[test_case('\u{202b}')]
    #[test_case('\u{202c}')]
    #[test_case('\u{202d}')]
    #[test_case('\u{202e}')]
    #[test_case('\u{2066}')]
    #[test_case('\u{2067}')]
    #[test_case('\u{2068}')]
    #[test_case('\u{2069}')]
    #[test_case('\u{feff}')]
    #[test_case('\u{034f}')]
    #[test_case('\u{115f}')]
    #[test_case('\u{3164}')]
    #[test_case('\u{ffa0}')]
    #[test_case('\u{180b}')]
    #[test_case('\u{fe0f}')]
    #[test_case('\u{e0100}')]
    #[test_case('\0')]
    #[test_case('\n')]
    #[test_case('\t')]
    fn control_in_operation_forces_review(control: char) {
        let mut request = shell_request();
        request.input = json!({"command":format!("pw{control}d")});
        assert!(!permission(&request).2);
    }

    #[test_case(())]
    fn desktop_and_phone_settle_the_same_question(_: ()) {
        let answers = Arc::new(AnswerBroker::default());
        let events = SessionEvents::new(Default::default());
        let mut question = QuestionEvent {
            questions: vec![AskedQuestion {
                question: "Where?".into(),
                options: vec![QuestionOption {
                    label: "Here".into(),
                    description: String::new(),
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let pending =
            futures_lite::future::block_on(answers.ask(&events.sender(1), question.clone()));
        let request = pending.request_id();
        question.request_id = request.to_owned();
        let phone = MobileSession {
            answers: Arc::clone(&answers),
            permissions: Arc::new(PermissionManager::new_nonpersistent(
                Default::default(),
                Default::default(),
                Default::default(),
            )),
            history: Default::default(),
            question: Some(question),
        };
        let tap = || {
            phone.answer(Choice::Option {
                request: request.to_owned(),
                index: 0,
            })
        };
        let start = Barrier::new(2);
        thread::scope(|scope| {
            let desktop = scope.spawn(|| {
                start.wait();
                answers.answer(request, "desktop".into())
            });
            start.wait();
            let accepted = tap();
            assert_ne!(desktop.join().unwrap(), accepted);
            assert_eq!(
                pending.try_recv().unwrap(),
                if accepted { r#"[["Here"]]"# } else { "desktop" }
            );
        });
        assert!(!tap());
    }
}
