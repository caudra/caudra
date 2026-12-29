//! The rows a session's notices draw, worded once for every front end: a goal's checks and
//! stops, autopilot's engagements and decisions, provider account moves, and what the harness wrote into
//! the conversation. A front end maps a [`SessionNotice`] onto its own rows and keeps only the
//! side effects of the event to itself.

pub mod autopilot;
mod format;
pub mod goal;
mod injected;
pub mod provider_accounts;
mod stored;

use serde::Serialize;

use crate::AgentEvent;

pub use format::{format_elapsed, markdown_code_span};
pub use injected::{
    Conversation, InjectedOrigin, InjectedRow, InjectedRows, injected_title, is_injected_item,
};
pub use stored::{NoticeLogs, NoticeSource, StoredNotice, log_row_position, stored_notices};

/// What a notice is about, named on the wire in snake case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    GoalEvaluation,
    GoalFinished,
    GoalDeferred,
    GoalLoopCap,
    GoalStalled,
    GoalWaiting,
    GoalTurnLimit,
    GoalEvaluationFailed,
    GoalCleared,
    Autopilot,
    AutopilotDecision,
    ModelRerouted,
    #[serde(rename = "account_switched")]
    ProviderAccountSwitched,
    #[serde(rename = "accounts_exhausted")]
    ProviderAccountsExhausted,
    Refused,
    Injected,
}

impl NoticeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GoalEvaluation => "goal_evaluation",
            Self::GoalFinished => "goal_finished",
            Self::GoalDeferred => "goal_deferred",
            Self::GoalLoopCap => "goal_loop_cap",
            Self::GoalStalled => "goal_stalled",
            Self::GoalWaiting => "goal_waiting",
            Self::GoalTurnLimit => "goal_turn_limit",
            Self::GoalEvaluationFailed => "goal_evaluation_failed",
            Self::GoalCleared => "goal_cleared",
            Self::Autopilot => "autopilot",
            Self::AutopilotDecision => "autopilot_decision",
            Self::ModelRerouted => "model_rerouted",
            Self::ProviderAccountSwitched => "account_switched",
            Self::ProviderAccountsExhausted => "accounts_exhausted",
            Self::Refused => "refused",
            Self::Injected => "injected",
        }
    }
}

/// How a notice reads, named on the wire in snake case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeTone {
    Info,
    Success,
    Warning,
    Error,
    Autopilot,
}

impl NoticeTone {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Autopilot => "autopilot",
        }
    }
}

/// One transcript row a session notice draws. Display only: nothing reads it back.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionNotice {
    pub kind: NoticeKind,
    pub tone: NoticeTone,
    pub text: String,
    /// The goal evaluation or autopilot decision the row draws, by its seq in the session's log,
    /// which a panel jumps to it by.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The first line of `text` is the row's title, and the rest a body it opens to.
    pub observation: bool,
    /// A later notice with the same slot replaces this row in place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

impl SessionNotice {
    fn new(kind: NoticeKind, tone: NoticeTone, text: String) -> Self {
        Self {
            kind,
            tone,
            text,
            seq: None,
            observation: false,
            slot: None,
        }
    }
}

/// The row `event` draws, if any. `now_ms` is when it arrived: a provider account row says how long a
/// limit lasts from then. A finished goal's row carries no seq, which the verdict before it had,
/// and an autopilot caveat is drawn only while its engagement runs, which the event alone does
/// not say: the front end that tracks either decides it. An injected message's row depends on
/// the ones before it, which [`InjectedRows`] follows.
pub fn session_notice(event: &AgentEvent, now_ms: u64) -> Option<SessionNotice> {
    match event {
        AgentEvent::Autopilot(event) => autopilot::autopilot_notice(event),
        AgentEvent::ProviderAccountRouted { .. }
        | AgentEvent::ModelRerouted(_)
        | AgentEvent::ProviderAccountExhausted(_) => {
            provider_accounts::provider_account_notice(event, now_ms)
        }
        event => goal::goal_notice(event),
    }
}
