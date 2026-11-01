//! What a headless host asks a side question over: the main conversation as
//! it commits, the prefix its last request bound, and where the spend goes.

use std::sync::Arc;

use caudra_providers::{Message, project_messages};
use caudra_storage::id::CaudraId;
use caudra_storage::media::MediaStore;
use caudra_storage::usage_ledger::LedgerPurpose;
use flume::WeakSender;

use super::{AsideQuestion, ConversationMark, run_aside};
use crate::agent::budget::Spend;
use crate::agent::task_runner::WorkflowHostContext;
use crate::context::{MainPrefix, RequestPrefix};
use crate::memory::compactor::Ledger;
use crate::types::{Envelope, HOST_EVENT_RUN_ID, TurnCompleteEvent};
use crate::{CancelToken, DoneReason, EventSender, History, SharedHistory, load_stored_media};

/// The history a side question's run leaves, which ends on its answer, and
/// how the run ended.
pub type AsideReply = (Vec<Message>, Result<DoneReason, String>);

/// Answers `question` over `messages` on the agent loop, in a context built
/// for this run alone. Building it changes nothing in the session: it
/// refreshes no remote workspace and resolves no model for the mode, since
/// the prefix names the provider and model. What the stored media of a
/// restored session only references is loaded first, so it goes out
/// attached.
pub async fn answer_aside(
    host: &WorkflowHostContext,
    prefix: &RequestPrefix,
    mut messages: Vec<Message>,
    store: &MediaStore,
    events: EventSender,
    cancel: CancelToken,
    question: AsideQuestion,
) -> AsideReply {
    load_stored_media(&mut messages, store).await;
    let mut history = History::new(messages);
    let call_id = CaudraId::generate().to_string();
    let ctx = host.chat_context(cancel, events, &call_id);
    let done = run_aside(&ctx, call_id, prefix, &mut history, question)
        .await
        .map_err(|error| error.to_string());
    (history.as_slice().to_vec(), done)
}

/// A headless session's main conversation, as a side question reads it.
#[derive(Clone)]
pub struct AsideSource {
    host: Arc<WorkflowHostContext>,
    conversation: SharedHistory,
    prefix: MainPrefix,
    /// The session's own events, weak so a side question never keeps the
    /// session's stream open.
    events: WeakSender<Envelope>,
    ledger: Ledger,
}

impl AsideSource {
    pub(crate) fn new(
        host: Arc<WorkflowHostContext>,
        conversation: SharedHistory,
        prefix: MainPrefix,
        events: WeakSender<Envelope>,
        ledger: Ledger,
    ) -> Self {
        Self {
            host,
            conversation,
            prefix,
            events,
            ledger,
        }
    }

    /// The prefix the conversation's last request in this process bound,
    /// `None` until one went out.
    pub fn prefix(&self) -> Option<Arc<RequestPrefix>> {
        self.prefix.load_full()
    }

    pub fn mark(&self) -> ConversationMark {
        ConversationMark::live(&self.conversation.load())
    }

    /// The conversation as it stands now and the mark that describes it,
    /// read as one load.
    pub fn conversation(&self) -> Result<(Vec<Message>, ConversationMark), String> {
        let snapshot = self.conversation.load_full();
        let messages = project_messages(&snapshot.messages).map_err(|error| error.to_string())?;
        Ok((messages, ConversationMark::live(&snapshot)))
    }

    pub async fn ask(
        &self,
        prefix: &RequestPrefix,
        messages: Vec<Message>,
        events: EventSender,
        cancel: CancelToken,
        question: AsideQuestion,
    ) -> AsideReply {
        let store = MediaStore::new(&self.ledger.state);
        answer_aside(
            &self.host, prefix, messages, &store, events, cancel, question,
        )
        .await
    }

    /// Files one of the side question's requests with the session: the
    /// session's events bill it, and the usage ledger keeps it.
    pub async fn bill(&self, turn: &TurnCompleteEvent) {
        let Some(sender) = self.events.upgrade() else {
            return;
        };
        Spend {
            events: EventSender::new(sender, HOST_EVENT_RUN_ID),
            ledger: Some(self.ledger.clone()),
        }
        .report(turn, LedgerPurpose::Btw)
        .await;
    }
}
