//! Approval gates: the agent asks the user to approve one op on a tab before it runs, as when the
//! user wants to confirm a message before it goes, or to see one request's secrets. Only the
//! agent asks for one; nothing in the browser decides an op needs it. The tab stays the agent's but the agent may not use it until
//! the user answers: approving runs the op as the agent's, rejecting tells the agent no, and
//! taking the tab over hands it to the user as a hold the agent waits for.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use caudra_storage::DescriptiveIdCandidates;
use serde_json::{Value, json};

use crate::BrowserError;
use crate::codrive::{self, CoDrive, MAX_REASON_CHARS, Waiting};
use crate::hold::{self, HandBack, HandBackState, Held};
use crate::names::MAX_NAME;
use crate::network::Secrets;
use crate::observe::{Element, Op};
use crate::perform::{self, Action};
use crate::tabs::{Browser, now_millis};
use crate::wire::{ApprovalOp, BrowserOp, TabApproval};

pub const APPROVAL_PREFIX: &str = "apr_";
/// Most characters of what an op types an approval shows the user.
pub const MAX_PREVIEW_CHARS: usize = 300;
pub const APPROVAL_NEEDS_SESSION: &str = "an approval needs a session to wait for the answer";
pub const APPROVAL_OPEN: &str = "the tab waits for the user to answer approval";
pub const APPROVAL_ASKED: &str = "the tab already waits for the user to answer approval";
pub const NOT_ASKING: &str = "the agent no longer waits for that approval";
pub const APPROVED_NOT_RUN: &str = "the user approved the op, but it did not run";
pub const APPROVAL_ENDED: &str = "the tab closed before the user answered the approval";
/// What a call that asked for an approval answers when the user has not answered yet.
pub const WAITING_STATUS: &str = "waiting";
/// Ended approvals a tab keeps until their waiters hear how they ended.
pub(crate) const MAX_ENDED_APPROVALS: usize = 4;

/// Numbers approvals across every browser, so no two of this process share an id.
static APPROVALS: AtomicU64 = AtomicU64::new(0);

/// What the user made of an approval.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Decision {
    /// Approved, and the op is running.
    Running,
    /// Approved and run: what it did, or why it did not run.
    Ran(Result<Value, String>),
    Rejected {
        note: Option<String>,
    },
    /// The user took the tab over, which started a hold under the approval's own id, so every
    /// wait for either is one wait.
    TakenOver,
}

/// What an approval lets run.
#[derive(Debug, Clone)]
pub(crate) enum Gate {
    /// An op, its element named by id and guard, and the element as it was when the agent asked,
    /// `None` for an op on the page.
    Op {
        action: Action,
        element: Option<Box<Element>>,
    },
    /// Showing the agent request `request` of the tab with its secrets, its response body too
    /// when `body`. `shown` is the request's method and URL with its secrets masked.
    Reveal {
        request: u64,
        body: bool,
        shown: String,
    },
}

/// The agent's request that the user approve what `gate` runs on a tab before it does.
#[derive(Debug, Clone)]
pub(crate) struct Approval {
    pub id: String,
    pub waiter: String,
    pub reason: String,
    /// When the agent asked, in milliseconds since the Unix epoch.
    pub since: u64,
    pub gate: Gate,
    /// The user's takeovers of the tab when the agent asked: the op runs only while there are
    /// no more.
    pub takeovers: u64,
    pub decision: Option<Decision>,
}

impl Approval {
    pub(crate) fn new(waiter: &str, reason: &str, gate: Gate, takeovers: u64) -> Self {
        let reason = codrive::clip(reason, MAX_REASON_CHARS);
        Self {
            id: approval_id(&reason),
            waiter: waiter.to_owned(),
            reason,
            since: u64::try_from(now_millis()).unwrap_or(u64::MAX),
            gate,
            takeovers,
            decision: None,
        }
    }

    /// Whether the user has not answered yet.
    pub(crate) fn asking(&self) -> bool {
        self.decision.is_none()
    }

    /// Whether the agent still may not use the tab: the user has not answered, or the op they
    /// approved still runs.
    pub(crate) fn open(&self) -> bool {
        matches!(self.decision, None | Some(Decision::Running))
    }

    /// Why the agent may not use the tab while the approval is open.
    pub(crate) fn refusal(&self) -> BrowserError {
        BrowserError::Refused(format!("{APPROVAL_OPEN} {}", self.id))
    }

    /// The approval as the tab list shows it, before the server names the waiting session.
    pub(crate) fn summary(&self) -> TabApproval {
        let asked = TabApproval {
            id: self.id.clone(),
            session: self.waiter.clone(),
            title: None,
            reason: self.reason.clone(),
            op: ApprovalOp::Browser(BrowserOp::Reveal),
            label: None,
            role: None,
            value: None,
            clipped: false,
            rect: None,
            since: self.since,
        };
        let (action, element) = match &self.gate {
            Gate::Op { action, element } => (action, element.as_deref()),
            Gate::Reveal { shown, .. } => {
                return TabApproval {
                    label: Some(shown.clone()),
                    ..asked
                };
            }
        };
        let secret = element.is_none_or(|element| element.sensitive);
        let value = action.value.as_deref();
        let shown = match action.op {
            Op::Press => !secret || !value.is_some_and(perform::types_text),
            Op::Type | Op::Select => !secret,
            _ => false,
        };
        let preview = value.filter(|_| shown);
        TabApproval {
            op: ApprovalOp::Page(action.op),
            label: element.map(|element| element.label.clone()),
            role: element.map(|element| element.role.clone()),
            value: preview.map(|value| value.chars().take(MAX_PREVIEW_CHARS).collect()),
            clipped: preview.is_some_and(|value| value.chars().nth(MAX_PREVIEW_CHARS).is_some()),
            rect: element.map(|element| element.bbox),
            ..asked
        }
    }

    /// The tab waiting for the user, as the push alerts tell of it.
    pub(crate) fn waiting(&self, project: &str, tab: &str) -> Waiting {
        Waiting {
            project: project.to_owned(),
            tab: tab.to_owned(),
            run: self.id.clone(),
            session: Some(self.waiter.clone()),
            reason: self.reason.clone(),
        }
    }

    /// The answer an await of this approval of tab `tab` gets, `None` while the user has not
    /// answered or the op they approved runs. A takeover answers `waiting` with the hold to await.
    pub(crate) fn answer(&self, tab: &str) -> Option<HandBack> {
        let waiting = HandBack::waiting(tab);
        Some(match self.decision.as_ref()? {
            Decision::Running => return None,
            Decision::Ran(ran) => HandBack {
                state: HandBackState::Approved,
                outcome: ran.as_ref().ok().cloned(),
                refusal: ran.as_ref().err().cloned(),
                ..waiting
            },
            Decision::Rejected { note } => HandBack {
                state: HandBackState::Rejected,
                note: note.clone(),
                ..waiting
            },
            Decision::TakenOver => HandBack {
                hold: Some(self.id.clone()),
                ..waiting
            },
        })
    }
}

/// An approval's id: `apr_`, what its reason spells, and a number no other approval has.
fn approval_id(reason: &str) -> String {
    let number = APPROVALS.fetch_add(1, Ordering::Relaxed) + 1;
    match DescriptiveIdCandidates::short(reason, MAX_NAME).and_then(|mut names| names.next()) {
        Some(name) => format!("{APPROVAL_PREFIX}{name}-{number}"),
        None => format!("{APPROVAL_PREFIX}{number}"),
    }
}

/// What the call that asked for approval `id` of tab `tab` answers once `answer` came: the op's
/// outcome marked approved, a rejection, a hold to wait for after the user took the tab over, or
/// that the user has not answered yet.
pub(crate) fn answered(tab: &str, id: &str, answer: HandBack) -> Result<Value, BrowserError> {
    match (answer.state, answer.outcome, answer.refusal, answer.hold) {
        (HandBackState::Approved, Some(mut outcome), _, _) => {
            outcome["approved"] = json!(true);
            Ok(outcome)
        }
        (HandBackState::Approved, None, refusal, _) => Err(BrowserError::Refused(format!(
            "{APPROVED_NOT_RUN}: {}",
            refusal.unwrap_or_default()
        ))),
        (HandBackState::Rejected, ..) => {
            let mut rejected = json!({ "tab": tab, "approved": false });
            if let Some(note) = answer.note {
                rejected["note"] = json!(note);
            }
            Ok(rejected)
        }
        (HandBackState::Waiting, _, _, Some(hold)) => Err(BrowserError::UserHolds(Held {
            tab: tab.to_owned(),
            hold,
        })),
        (HandBackState::Waiting, _, _, None) => {
            Ok(json!({ "tab": tab, "approval": id, "status": WAITING_STATUS }))
        }
        (HandBackState::HandedBack | HandBackState::Stopped | HandBackState::Closed, ..) => {
            Err(BrowserError::Refused(APPROVAL_ENDED.to_owned()))
        }
    }
}

impl Browser {
    /// Asks the user to approve `approval`'s op on tab `id`: answered with the approval's id.
    /// Refused while the user controls the tab or another approval of it is open.
    pub(crate) fn ask_approval(
        &self,
        id: &str,
        approval: Approval,
    ) -> Result<String, BrowserError> {
        let asked = approval.id.clone();
        self.with_tab(id, |tab| tab.ask(approval))
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))??;
        self.publish_tabs();
        Ok(asked)
    }

    /// The user approves approval `approval` of tab `id`, whose op then runs as the agent's.
    pub fn approve(self: &Arc<Self>, id: &str, approval: &str) -> Result<(), BrowserError> {
        let (approved, project) = self.decide(id, approval, Decision::Running)?;
        tokio::spawn(Arc::clone(self).run_approved(id.to_owned(), approved, project));
        Ok(())
    }

    /// The user rejects approval `approval` of tab `id`, telling the agent why in `note`.
    pub fn reject(
        &self,
        id: &str,
        approval: &str,
        note: Option<String>,
    ) -> Result<(), BrowserError> {
        let note = hold::note(note).map_err(BrowserError::Refused)?;
        self.decide(id, approval, Decision::Rejected { note })?;
        Ok(())
    }

    /// The user takes tab `id` over to do approval `approval`'s op by hand: the agent waits for
    /// the hand-back.
    pub fn take_over_approval(&self, id: &str, approval: &str) -> Result<(), BrowserError> {
        self.with_tab(id, |tab| tab.take_for_approval(approval))
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))??;
        self.taken_over(id);
        self.holds_changed(true);
        self.publish_tabs();
        Ok(())
    }

    /// Records the user's `decision` on approval `approval` of tab `id`, which must still ask:
    /// answered with the approval as it was asked for and the tab's project.
    fn decide(
        &self,
        id: &str,
        approval: &str,
        decision: Decision,
    ) -> Result<(Approval, String), BrowserError> {
        let decided = self
            .with_tab(id, |tab| {
                let project = tab.project.clone();
                tab.asking_approval(approval).map(|asked| {
                    asked.decision = Some(decision);
                    (asked.clone(), project)
                })
            })
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?
            .ok_or_else(|| BrowserError::Refused(NOT_ASKING.to_owned()))?;
        self.holds_changed(true);
        self.publish_tabs();
        Ok(decided)
    }

    /// Runs what the user approved on tab `id` of project `project`, while the user did not take
    /// the tab over since the agent asked. Its waiter hears what it did unless the user took the
    /// tab over meanwhile.
    async fn run_approved(self: Arc<Self>, id: String, approval: Approval, project: String) {
        let ran = match approval.gate.clone() {
            Gate::Op { action, .. } => self.run_op(&id, &approval, &project, action).await,
            Gate::Reveal { request, body, .. } => match self.approved_runs(&id, &approval) {
                Ok(()) => {
                    let waiter = Some(approval.waiter.as_str());
                    self.request_answer(&id, waiter, request, body, Secrets::Revealed)
                        .await
                }
                Err(error) => Err(error),
            },
        };
        let ran = Decision::Ran(ran.map_err(|error| error.to_string()));
        let recorded = self.with_tab(&id, |tab| tab.ran(&approval.id, ran));
        self.holds_changed(recorded.unwrap_or_default());
    }

    /// Runs `action` as the agent's actions run: once the action under way finished, with its
    /// guard checked again.
    async fn run_op(
        self: &Arc<Self>,
        id: &str,
        approval: &Approval,
        project: &str,
        action: Action,
    ) -> Result<Value, BrowserError> {
        let fence = self.fence(id)?;
        let _acting = fence.lock().await;
        self.approved_runs(id, approval)?;
        self.admit_action(id)?;
        let outcome = perform::perform(self, id, project, action).await?;
        let _ = self.co_drive(id, CoDrive::stepped);
        Ok(json!(outcome))
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const TAB: &str = "tab_inbox";
    const WAITER: &str = "s1";
    const REASON: &str = "Send the reply to Bianca";
    const NOTE: &str = "not yet";
    const TYPED: &str = "Thanks!";
    const ENTER: &str = "Enter";
    const CHARACTER: &str = "Shift+K";
    const SPACED: &str = "  indented\nlast line\n";
    const SHOWN_REQUEST: &str = "POST https://h/login?code=<redacted, 6 chars>";

    fn element(sensitive: bool) -> Element {
        serde_json::from_value(json!({
            "id": "e4", "role": "textbox", "label": "Message", "value": "", "sensitive": sensitive,
            "checked": null, "expanded": null, "selected": null, "disabled": false,
            "ops": ["type"], "bbox": [10, 20, 300, 40], "in_viewport": true, "nearby": "",
        }))
        .unwrap()
    }

    fn asked(op: Op, value: &str, sensitive: bool) -> Approval {
        let action = Action {
            op,
            element: Some("e4".to_owned()),
            guard: Some("g".to_owned()),
            value: Some(value.to_owned()),
            label: None,
            role: None,
        };
        let gate = Gate::Op {
            action,
            element: Some(Box::new(element(sensitive))),
        };
        Approval::new(WAITER, REASON, gate, 0)
    }

    #[test]
    fn an_approval_is_named_after_its_reason() {
        let approval = asked(Op::Click, "", false);

        assert!(
            approval.id.starts_with("apr_send-reply-bianca-"),
            "{}",
            approval.id
        );
    }

    #[test_case(Op::Type, false, TYPED, Some(TYPED) ; "typed_text_shows")]
    #[test_case(Op::Type, true, TYPED, None ; "a_sensitive_field_hides_it")]
    #[test_case(Op::Click, false, TYPED, None ; "a_click_types_nothing")]
    #[test_case(Op::Press, true, ENTER, Some(ENTER) ; "a_key_that_types_nothing_shows_in_a_sensitive_field")]
    #[test_case(Op::Press, true, CHARACTER, None ; "a_character_hides_in_a_sensitive_field")]
    #[test_case(Op::Press, false, CHARACTER, Some(CHARACTER) ; "a_character_shows_elsewhere")]
    fn the_user_sees_what_the_op_would_type(
        op: Op,
        sensitive: bool,
        value: &str,
        shown: Option<&str>,
    ) {
        let summary = asked(op, value, sensitive).summary();

        assert_eq!(summary.value.as_deref(), shown);
        assert_eq!(summary.label.as_deref(), Some("Message"));
        assert_eq!(summary.rect, Some([10, 20, 300, 40]));
    }

    #[test]
    fn a_reveal_shows_the_user_which_request() {
        let gate = Gate::Reveal {
            request: 4,
            body: true,
            shown: SHOWN_REQUEST.to_owned(),
        };

        let summary = Approval::new(WAITER, REASON, gate, 0).summary();

        assert_eq!(summary.op, ApprovalOp::Browser(BrowserOp::Reveal));
        assert_eq!(summary.label.as_deref(), Some(SHOWN_REQUEST));
        assert_eq!((summary.value, summary.rect), (None, None));
    }

    #[test]
    fn a_long_value_is_clipped_and_says_so() {
        let long = "x".repeat(MAX_PREVIEW_CHARS + 10);

        let summary = asked(Op::Type, &long, false).summary();

        assert_eq!(summary.value.unwrap().chars().count(), MAX_PREVIEW_CHARS);
        assert!(summary.clipped);
    }

    #[test]
    fn a_value_shows_as_typed() {
        let summary = asked(Op::Type, SPACED, false).summary();

        assert_eq!(summary.value.as_deref(), Some(SPACED));
        assert!(!summary.clipped);
    }

    #[test_case(None ; "unanswered")]
    #[test_case(Some(Decision::Running) ; "running")]
    fn an_open_approval_answers_nothing(decision: Option<Decision>) {
        let mut approval = asked(Op::Click, "", false);
        approval.decision = decision;

        assert!(approval.open());
        assert_eq!(approval.answer(TAB), None);
    }

    #[test]
    fn an_approved_op_answers_its_outcome_marked_approved() {
        let mut approval = asked(Op::Click, "", false);
        approval.decision = Some(Decision::Ran(Ok(json!({ "tab": TAB, "op": "click" }))));

        let answer = approval.answer(TAB).unwrap();

        assert_eq!(
            answered(TAB, &approval.id, answer),
            Ok(json!({ "tab": TAB, "op": "click", "approved": true }))
        );
    }

    #[test]
    fn an_approved_op_that_did_not_run_is_refused_with_why() {
        let mut approval = asked(Op::Click, "", false);
        approval.decision = Some(Decision::Ran(Err(NOTE.to_owned())));

        let answer = approval.answer(TAB).unwrap();

        assert_eq!(
            answered(TAB, &approval.id, answer),
            Err(BrowserError::Refused(format!("{APPROVED_NOT_RUN}: {NOTE}")))
        );
    }

    #[test_case(Some(NOTE), json!({ "tab": TAB, "approved": false, "note": NOTE }) ; "with_a_note")]
    #[test_case(None, json!({ "tab": TAB, "approved": false }) ; "without_a_note")]
    fn a_rejection_answers_not_approved(note: Option<&str>, expected: Value) {
        let mut approval = asked(Op::Click, "", false);
        approval.decision = Some(Decision::Rejected {
            note: note.map(str::to_owned),
        });

        let answer = approval.answer(TAB).unwrap();

        assert_eq!(answered(TAB, &approval.id, answer), Ok(expected));
    }

    #[test]
    fn a_takeover_answers_the_hold_to_wait_for() {
        let mut approval = asked(Op::Click, "", false);
        approval.decision = Some(Decision::TakenOver);

        let answer = approval.answer(TAB).unwrap();

        assert_eq!(
            answered(TAB, &approval.id, answer),
            Err(BrowserError::UserHolds(Held {
                tab: TAB.to_owned(),
                hold: approval.id.clone()
            }))
        );
    }

    #[test]
    fn an_unanswered_approval_tells_the_call_to_wait() {
        let approval = asked(Op::Click, "", false);

        assert_eq!(
            answered(TAB, &approval.id, HandBack::waiting(TAB)),
            Ok(json!({ "tab": TAB, "approval": approval.id, "status": WAITING_STATUS }))
        );
    }
}
