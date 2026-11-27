//! The side conversation a run of [`super::run_aside`] answers in: the prefix
//! it continues and a history that starts as the conversation it forked and
//! grows with each exchange, tool turns included.

use std::sync::Arc;

use caudra_providers::{ContentBlock, Message, Role};

use super::AsideQuestion;
use crate::HistorySnapshot;
use crate::context::RequestPrefix;

const CLARIFICATION_REMINDER: &str = "The user is clarifying a pending question form, not answering it. \
The asking agent is still waiting. Explain the question or choices; do not select, submit, or change \
answers. The following is the question currently being viewed, not a user decision:";
const SUGGESTION_REMINDER: &str = "The user wants a suggested answer to a pending question form. \
The asking agent is still waiting and hears nothing from this thread. The user reviews the \
suggestion before answering the agent. The following is the form as it stands:";
const ROUND_SEPARATOR: &str = "\n\n";
/// Leads the first question after the thread caught up with a conversation
/// that moved on, over the exchanges it had before. Quoting them in one
/// message keeps the conversation's cached prefix reachable, and saying they
/// are older keeps the model from defending an answer the conversation has
/// since overtaken.
const REBASE_REMINDER: &str = "<system-reminder>\n# Earlier side questions\n\nThe side \
questions quoted below were answered from an earlier point in the conversation, which has moved \
on since. They are quoted for continuity only. Where they disagree with the conversation as it \
now stands, the conversation is right; say so when a new answer corrects an old one.\n\
</system-reminder>";
/// How many earlier exchanges a caught-up thread quotes. Older ones are only
/// counted, so a long thread cannot grow its request without bound.
const MAX_REPLAYED_EXCHANGES: usize = 10;
const OMITTED_PREFIX: &str = "(";
const OMITTED_SUFFIX: &str = " earlier exchanges left out)";
const QUESTION_OPEN: &str = "<question>\n";
const QUESTION_CLOSE: &str = "\n</question>\n";
const ANSWER_OPEN: &str = "<answer>\n";
const ANSWER_CLOSE: &str = "\n</answer>";

/// How far a conversation had got when a thread read it. Equal marks mean the
/// thread's base is still the whole conversation; a conversation only grows
/// or starts a new epoch, and a finished task's never changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConversationMark {
    epoch: Option<u64>,
    len: usize,
}

impl ConversationMark {
    /// A conversation that is still open, as its mirror holds it now.
    pub fn live(snapshot: &HistorySnapshot) -> Self {
        Self {
            epoch: Some(snapshot.epoch),
            len: snapshot.messages.len(),
        }
    }

    /// A conversation that no longer changes, such as a finished task's.
    pub fn kept(len: usize) -> Self {
        Self { epoch: None, len }
    }

    /// The conversation's epoch, `None` once it no longer changes, and how
    /// many messages it held.
    pub fn parts(self) -> (Option<u64>, usize) {
        (self.epoch, self.len)
    }

    /// The mark [`Self::parts`] came from.
    pub fn from_parts(epoch: Option<u64>, len: usize) -> Self {
        Self { epoch, len }
    }
}

/// The text of a message, without its reasoning or tool calls.
pub fn message_text(message: &Message) -> Option<String> {
    let text: Vec<&str> = message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let text = text.join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// What the model said last, which is what a later quote of the exchange
/// keeps once its tool turns are dropped.
pub fn final_answer(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .filter(|message| matches!(message.role, Role::Assistant))
        .find_map(message_text)
        .unwrap_or_default()
}

/// A side conversation forked from another: the prefix it continues, pinned,
/// and a history that starts as the conversation it forked and grows with
/// every exchange, tool turns included. The agent projects it exactly as the
/// live request does, so the provider reads the cached prefix. Nothing here
/// is persisted.
#[derive(Clone)]
pub struct AsideThread {
    prefix: Arc<RequestPrefix>,
    messages: Vec<Message>,
    mark: ConversationMark,
    /// Exchanges asked over an earlier base, quoted rather than replayed.
    earlier: Vec<(String, String)>,
    /// Earlier exchanges too old to quote.
    omitted: usize,
    /// The questions answered over the current base, with the answer each
    /// ended on: what a rebase quotes once their tool turns are dropped.
    answered: Vec<(String, String)>,
    pending: Option<AsideQuestion>,
    clarification_context: Option<String>,
}

impl AsideThread {
    pub fn new(prefix: Arc<RequestPrefix>, messages: Vec<Message>, mark: ConversationMark) -> Self {
        Self {
            prefix,
            messages,
            mark,
            earlier: Vec::new(),
            omitted: 0,
            answered: Vec::new(),
            pending: None,
            clarification_context: None,
        }
    }

    /// Moves the thread onto the conversation as it stands now. The answers
    /// so far were given over the old base, so they become quoted context
    /// for the next question, and their tool turns are left behind.
    pub fn rebase(
        &mut self,
        prefix: Arc<RequestPrefix>,
        base: Vec<Message>,
        mark: ConversationMark,
    ) {
        self.earlier.append(&mut self.answered);
        let excess = self.earlier.len().saturating_sub(MAX_REPLAYED_EXCHANGES);
        self.earlier.drain(..excess);
        self.omitted += excess;
        self.prefix = prefix;
        self.messages = base;
        self.mark = mark;
    }

    /// The earlier exchanges as the quote that leads the first question.
    fn digest(&self) -> Option<String> {
        if self.earlier.is_empty() {
            return None;
        }
        let mut digest = REBASE_REMINDER.to_owned();
        if self.omitted > 0 {
            digest.push_str(&format!(
                "{ROUND_SEPARATOR}{OMITTED_PREFIX}{}{OMITTED_SUFFIX}",
                self.omitted
            ));
        }
        for (question, answer) in &self.earlier {
            digest.push_str(&format!(
                "{ROUND_SEPARATOR}{QUESTION_OPEN}{question}{QUESTION_CLOSE}{ANSWER_OPEN}{answer}{ANSWER_CLOSE}"
            ));
        }
        Some(digest)
    }

    /// A question that never settled is replaced rather than kept: the run
    /// that carried it failed, so the model never answered it.
    pub fn ask(&mut self, question: AsideQuestion) {
        self.pending = Some(question);
    }

    pub fn ask_clarification(&mut self, mut question: AsideQuestion, context: String) {
        let changed = self.clarification_context.as_ref() != Some(&context)
            || self.pending.is_some()
            || self.answered.is_empty();
        if changed {
            question.text = format!("{CLARIFICATION_REMINDER}\n\n{context}\n\n{}", question.text);
        }
        self.clarification_context = Some(context);
        self.ask(question);
    }

    /// A suggestion reads the whole form whatever the thread saw before, so
    /// the numbers its reply answers by are the ones `context` shows. The
    /// next clarification states the form and its reminder again, since the
    /// last instruction the model read asked for answers, not explanations.
    pub fn ask_suggestion(&mut self, mut question: AsideQuestion, context: String) {
        question.text = format!("{SUGGESTION_REMINDER}\n\n{context}\n\n{}", question.text);
        self.clarification_context = None;
        self.ask(question);
    }

    /// The pending question as the model reads it. After a rebase the quoted
    /// earlier exchanges ride the first question only: a later copy would
    /// say nothing new and move the cache boundary for every follow-up.
    pub fn question(&self) -> String {
        let question = self
            .pending
            .as_ref()
            .map_or_else(String::new, |pending| pending.text.clone());
        match self.digest().filter(|_| self.answered.is_empty()) {
            Some(digest) => format!("{digest}{ROUND_SEPARATOR}{question}"),
            None => question,
        }
    }

    /// The pending question as it goes out: [`Self::question`]'s text with
    /// what the composer attached to it.
    pub fn asked(&self) -> AsideQuestion {
        AsideQuestion {
            text: self.question(),
            ..self.pending.clone().unwrap_or_default()
        }
    }

    /// Files the pending question with the history its run left, which ends
    /// on the answer. No answer, which is what a failed or stopped run
    /// leaves, drops the question instead, along with whatever the run did.
    pub fn settle(&mut self, answered: Option<Vec<Message>>) {
        let Some(question) = self.pending.take() else {
            return;
        };
        match answered {
            Some(messages) => {
                self.answered.push((question.text, final_answer(&messages)));
                self.messages = messages;
            }
            None => self.clarification_context = None,
        }
    }

    pub fn prefix(&self) -> &Arc<RequestPrefix> {
        &self.prefix
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn mark(&self) -> ConversationMark {
        self.mark
    }

    /// The question waiting for its answer, as the composer attached it.
    pub fn pending_question(&self) -> Option<&AsideQuestion> {
        self.pending.as_ref()
    }

    pub fn pending(&self) -> Option<&str> {
        self.pending.as_ref().map(|pending| pending.text.as_str())
    }

    pub fn exchange_count(&self) -> usize {
        self.answered.len()
    }

    pub fn quoted_count(&self) -> usize {
        self.earlier.len()
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::provider::{BoxFuture, Provider};
    use caudra_providers::{
        CacheKey, Model, ModelInfo, ProviderEvent, RequestOptions, StreamResponse,
    };
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::AgentError;

    const MODEL_SPEC: &str = "anthropic/claude-sonnet-4-5";
    const Q: &str = "why sqlite?";
    const FOLLOW_UP: &str = "and why not postgres?";
    const ANSWER: &str = "it ships in the binary";
    const LOOKING: &str = "the config decides";
    const BASE: &str = "let's pick a database";
    const NEWER: &str = "we switched to postgres";
    const SYSTEM: &str = "system";
    const TOOL: &str = "file_read";
    const CALL: &str = "call-1";
    const CLARIFY_STORAGE: &str = "About: Q1/2 · Storage\nWhich database?\nSQLite\nPostgreSQL";
    const CLARIFY_DEPLOYMENT: &str = "About: Q2/2 · Deployment\nWhere should it run?\nLocal\nCloud";
    const REBASE_MSG: &str =
        "a caught-up thread quotes its earlier exchanges in its first question";

    struct Unused;

    impl Provider for Unused {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            unreachable!("a thread never sends")
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            unreachable!("a thread never lists")
        }
    }

    fn prefix() -> Arc<RequestPrefix> {
        Arc::new(RequestPrefix {
            provider: Arc::new(Unused),
            model: Model::from_spec(MODEL_SPEC).unwrap(),
            system: SYSTEM.into(),
            tools: json!([]),
            opts: RequestOptions::default(),
            cache_key: None,
            plan: None,
        })
    }

    fn thread() -> AsideThread {
        AsideThread::new(
            prefix(),
            vec![Message::user(BASE.into())],
            ConversationMark::default(),
        )
    }

    fn base_texts(thread: &AsideThread) -> Vec<String> {
        thread.messages().iter().filter_map(message_text).collect()
    }

    fn assistant(content: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::Assistant,
            content,
            ..Default::default()
        }
    }

    fn text(text: &str) -> ContentBlock {
        ContentBlock::Text { text: text.into() }
    }

    /// The history a run leaves when it reads a file before it answers.
    fn answered(thread: &AsideThread, question: &str) -> Vec<Message> {
        let mut messages = thread.messages().to_vec();
        messages.extend([
            Message::user(question.into()),
            assistant(vec![
                text(LOOKING),
                ContentBlock::tool_use(CALL, TOOL, json!({})),
            ]),
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: CALL.into(),
                    content: LOOKING.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
            assistant(vec![text(ANSWER)]),
        ]);
        messages
    }

    fn settle_answered(thread: &mut AsideThread) {
        let question = thread.question();
        let messages = answered(thread, &question);
        thread.settle(Some(messages));
    }

    #[test_case(false ; "same_question")]
    #[test_case(true ; "different_question")]
    fn clarification_context_follows_focus_without_repeating_unchanged_questions(changed: bool) {
        let mut thread = thread();
        thread.ask_clarification(AsideQuestion::text(Q), CLARIFY_STORAGE.into());
        let initial = thread.question();
        assert!(initial.contains(CLARIFICATION_REMINDER));
        assert!(initial.contains(CLARIFY_STORAGE));
        assert!(initial.ends_with(Q));
        settle_answered(&mut thread);

        let context = if changed {
            CLARIFY_DEPLOYMENT
        } else {
            CLARIFY_STORAGE
        };
        thread.ask_clarification(AsideQuestion::text(FOLLOW_UP), context.into());
        let follow_up = thread.question();
        if changed {
            assert!(follow_up.contains(CLARIFY_DEPLOYMENT));
        } else {
            assert_eq!(follow_up, FOLLOW_UP);
        }
    }

    #[test]
    fn a_clarification_after_a_suggestion_restates_the_reminder() {
        let mut thread = thread();
        thread.ask_suggestion(AsideQuestion::text(Q), CLARIFY_STORAGE.into());
        settle_answered(&mut thread);

        thread.ask_clarification(AsideQuestion::text(FOLLOW_UP), CLARIFY_STORAGE.into());

        let follow_up = thread.question();
        assert!(follow_up.contains(CLARIFICATION_REMINDER));
        assert!(follow_up.contains(CLARIFY_STORAGE));
    }

    #[test_case(false ; "interrupted")]
    #[test_case(true ; "failed")]
    fn clarification_retry_keeps_context_that_never_settled(failed: bool) {
        let mut thread = thread();
        thread.ask_clarification(AsideQuestion::text(Q), CLARIFY_STORAGE.into());
        settle_answered(&mut thread);
        thread.ask_clarification(AsideQuestion::text(FOLLOW_UP), CLARIFY_DEPLOYMENT.into());
        if failed {
            thread.settle(None);
        }
        thread.ask_clarification(AsideQuestion::text(FOLLOW_UP), CLARIFY_DEPLOYMENT.into());
        assert!(thread.question().contains(CLARIFY_DEPLOYMENT));
        assert_eq!(thread.exchange_count(), 1);
    }

    /// The thread keeps what the run did, tool turns included, so the next
    /// question extends the same lineage and the provider reads it cached.
    #[test]
    fn an_answer_files_the_whole_run_and_the_follow_up_extends_it() {
        let mut thread = thread();
        thread.ask(AsideQuestion::text(Q));
        let run = answered(&thread, Q);
        thread.settle(Some(run.clone()));
        thread.ask(AsideQuestion::text(FOLLOW_UP));

        assert_eq!(
            serde_json::to_value(thread.messages()).unwrap(),
            serde_json::to_value(&run).unwrap()
        );
        assert_eq!(thread.exchange_count(), 1);
        assert_eq!(thread.question(), FOLLOW_UP, "a follow-up is sent as typed");
    }

    #[test]
    fn an_unanswered_question_leaves_the_thread() {
        let mut thread = thread();
        thread.ask(AsideQuestion::text(Q));
        thread.settle(None);
        assert_eq!(thread.exchange_count(), 0);
        assert!(thread.pending().is_none());
        assert_eq!(base_texts(&thread), [BASE], "only the base remains");
    }

    #[test]
    fn a_question_asked_over_a_failed_one_replaces_it() {
        let mut thread = thread();
        thread.ask(AsideQuestion::text(Q));
        thread.ask(AsideQuestion::text(FOLLOW_UP));
        assert_eq!(thread.pending(), Some(FOLLOW_UP));
        assert_eq!(thread.question(), FOLLOW_UP);
    }

    fn rebased(exchanges: usize) -> AsideThread {
        let mut thread = thread();
        for _ in 0..exchanges {
            thread.ask(AsideQuestion::text(Q));
            settle_answered(&mut thread);
        }
        thread.rebase(
            prefix(),
            vec![Message::user(BASE.into()), Message::user(NEWER.into())],
            ConversationMark::kept(2),
        );
        thread.ask(AsideQuestion::text(FOLLOW_UP));
        thread
    }

    #[test]
    fn a_rebased_thread_quotes_its_earlier_exchanges_over_the_new_base() {
        let thread = rebased(1);
        assert_eq!(base_texts(&thread), [BASE, NEWER], "{REBASE_MSG}");
        let question = thread.question();
        assert!(question.starts_with(REBASE_REMINDER), "{REBASE_MSG}");
        assert!(question.contains(&format!("{QUESTION_OPEN}{Q}{QUESTION_CLOSE}")));
        assert!(question.contains(&format!("{ANSWER_OPEN}{ANSWER}{ANSWER_CLOSE}")));
        assert!(
            !question.contains(LOOKING),
            "a quote keeps the final answer alone"
        );
        assert!(question.ends_with(FOLLOW_UP));
        assert!(!question.contains(OMITTED_SUFFIX));
    }

    #[test]
    fn the_quote_rides_only_the_first_question_after_a_rebase() {
        let mut thread = rebased(1);
        settle_answered(&mut thread);
        thread.ask(AsideQuestion::text(Q));
        assert_eq!(thread.question(), Q);
        assert_eq!(thread.quoted_count(), 1);
    }

    #[test]
    fn a_long_thread_quotes_only_its_latest_exchanges() {
        let extra = 2;
        let thread = rebased(MAX_REPLAYED_EXCHANGES + extra);
        let question = thread.question();
        assert_eq!(thread.quoted_count(), MAX_REPLAYED_EXCHANGES);
        assert!(question.contains(&format!("{OMITTED_PREFIX}{extra}{OMITTED_SUFFIX}")));
        assert_eq!(
            question.matches(QUESTION_OPEN).count(),
            MAX_REPLAYED_EXCHANGES
        );
    }

    #[test]
    fn the_final_answer_is_the_last_assistant_text() {
        let thread = thread();
        let mut messages = answered(&thread, Q);
        assert_eq!(final_answer(&messages), ANSWER);
        messages.push(assistant(vec![ContentBlock::tool_use(
            CALL,
            TOOL,
            json!({}),
        )]));
        assert_eq!(
            final_answer(&messages),
            ANSWER,
            "a turn without text says nothing"
        );
        assert_eq!(final_answer(&[]), "");
    }
}
