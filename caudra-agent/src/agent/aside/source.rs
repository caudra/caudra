//! What a headless host asks a side question over: the main conversation as
//! it commits, the prefix its last request bound, and where the spend goes.

use std::sync::Arc;

use caudra_providers::Message;
use caudra_storage::media::MediaStore;
use caudra_storage::usage_ledger::LedgerPurpose;
use flume::WeakSender;
use smol::Task;

use super::{AsideQuestion, run_aside};
use crate::agent::budget::{record_spend, spend_event};
use crate::agent::task_runner::TaskHostContext;
use crate::context::{MainPrefix, RequestPrefix};
use crate::memory::compactor::Ledger;
use crate::types::{AgentEvent, Envelope, HOST_EVENT_RUN_ID, TurnCompleteEvent};
use crate::{
    CancelToken, DoneReason, EventSender, History, HistorySnapshot, SharedHistory,
    load_stored_media,
};

/// The history a side question's run leaves, which ends on its answer, and
/// how the run ended.
pub type AsideReply = (Vec<Message>, Result<DoneReason, String>);

/// Answers `question` over `messages` on the agent loop, in a context built
/// for this run alone. Building it changes nothing in the session: it
/// resolves no model for the mode, since the prefix names the provider and
/// model. What the stored media of a
/// restored session only references is loaded first, so it goes out
/// attached.
pub async fn answer_aside(
    host: &TaskHostContext,
    prefix: &RequestPrefix,
    mut messages: Vec<Message>,
    store: &MediaStore,
    events: EventSender,
    cancel: CancelToken,
    question: AsideQuestion,
) -> AsideReply {
    load_stored_media(&mut messages, store).await;
    let mut history = History::new(messages);
    let call_id = host.call_ids.fresh();
    let ctx = host.chat_context(cancel, events, &call_id);
    let done = match run_aside(&ctx, call_id, prefix, &mut history, question).await {
        Ok(DoneReason::Refusal) => history
            .refusal()
            .map_or(Ok(DoneReason::Refusal), |told| Err(told.to_owned())),
        done => done.map_err(|error| error.to_string()),
    };
    (history.as_slice().to_vec(), done)
}

/// A headless session's main conversation, as a side question reads it.
#[derive(Clone)]
pub struct AsideSource {
    host: Arc<TaskHostContext>,
    conversation: SharedHistory,
    prefix: MainPrefix,
    /// The session's own events, weak so a side question never keeps the
    /// session's stream open.
    events: WeakSender<Envelope>,
    ledger: Ledger,
}

impl AsideSource {
    pub(crate) fn new(
        host: Arc<TaskHostContext>,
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

    /// Binds the prefix side questions continue, as the session's next
    /// request would, for a front end's tests.
    #[cfg(debug_assertions)]
    pub fn bind(&self, prefix: Option<RequestPrefix>) {
        self.prefix.store(prefix.map(Arc::new));
    }

    /// The main conversation as it stands now.
    pub(crate) fn conversation(&self) -> Arc<HistorySnapshot> {
        self.conversation.load_full()
    }

    /// Puts `event` on the session's stream beside its runs, unless the
    /// session stopped taking events.
    pub(crate) fn publish(&self, event: impl Into<AgentEvent>) {
        if let Some(sender) = self.events.upgrade() {
            let _ = EventSender::new(sender, HOST_EVENT_RUN_ID).send(event);
        }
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

    /// Files one of the side question's requests with the session, without
    /// waiting on storage: the session's events bill it, and its writer keeps
    /// it in the usage ledger. A session that can no longer take the event
    /// never ledgers it, so the returned task writes the row instead.
    pub fn bill(&self, turn: &TurnCompleteEvent) -> Option<Task<()>> {
        let spend = spend_event(turn, LedgerPurpose::Btw);
        let delivered = self.events.upgrade().is_some_and(|sender| {
            EventSender::new(sender, HOST_EVENT_RUN_ID)
                .send(spend)
                .is_ok()
        });
        if delivered {
            return None;
        }
        let ledger = self.ledger.clone();
        let turn = turn.clone();
        Some(smol::spawn(async move {
            record_spend(&ledger, &turn, LedgerPurpose::Btw).await;
        }))
    }
}

#[cfg(test)]
mod tests {
    use arc_swap::ArcSwap;
    use caudra_providers::{Billing, TokenUsage};
    use caudra_storage::StateDir;
    use caudra_storage::usage_ledger::UsageLedger;
    use flume::{Receiver, Sender};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::agent::HistorySnapshot;
    use crate::cancel::CancelMap;
    use crate::tools::test_support::stub_ctx;
    use crate::types::AgentEvent;

    const BTW_MODEL: &str = "btw-model";
    const BTW_PROVIDER: &str = "btw-provider";
    const BTW_INPUT: u64 = 120;
    const BTW_COST: f64 = 0.25;
    const PROJECT: &str = "/work/project";
    const SPEND_UNHEARD: &str = "the session must hear the spend once";

    /// What became of the session's event stream by the time a request is
    /// billed.
    enum Session {
        Listening,
        /// The session dropped every sender: it has stopped.
        Stopped,
        /// The session's forwarder dropped its receiver.
        Deaf,
    }

    fn btw_turn() -> TurnCompleteEvent {
        TurnCompleteEvent {
            message: Message::default(),
            usage: TokenUsage {
                input: BTW_INPUT,
                ..TokenUsage::default()
            },
            model: BTW_MODEL.into(),
            provider: BTW_PROVIDER.into(),
            purpose: LedgerPurpose::Btw,
            interrupted: false,
            cost: Some(BTW_COST),
            billing: Billing::Api,
            provider_account: None,
            context_size: None,
            context_window: 0,
        }
    }

    fn source_over(events: WeakSender<Envelope>, state: &StateDir) -> AsideSource {
        let ctx = stub_ctx(&AgentMode::Build);
        let provider = Arc::clone(&ctx.provider);
        let model = Arc::clone(&ctx.model);
        let host = TaskHostContext::from_tool_context(
            &ctx,
            Arc::new(move || (Arc::clone(&provider), Arc::clone(&model))),
            Arc::new(|| AgentMode::Build),
            Arc::new(CancelMap::new()),
        );
        AsideSource::new(
            Arc::new(host),
            Arc::new(ArcSwap::from_pointee(HistorySnapshot::default())),
            MainPrefix::default(),
            events,
            Ledger {
                state: state.clone(),
                cwd: PROJECT.into(),
            },
        )
    }

    fn session_in(
        session: &Session,
    ) -> (
        WeakSender<Envelope>,
        Option<Sender<Envelope>>,
        Option<Receiver<Envelope>>,
    ) {
        let (sender, receiver) = flume::unbounded();
        let events = sender.downgrade();
        match session {
            Session::Listening => (events, Some(sender), Some(receiver)),
            Session::Stopped => (events, None, Some(receiver)),
            Session::Deaf => (events, Some(sender), None),
        }
    }

    /// A request is billed exactly once: through the session's events while
    /// it takes them, whose writer ledgers it, or straight to the ledger
    /// once it cannot, never both and never neither.
    #[test_case(Session::Listening, false; "through_the_session")]
    #[test_case(Session::Stopped, true; "the_session_stopped")]
    #[test_case(Session::Deaf, true; "the_session_stopped_listening")]
    fn a_side_request_is_billed_exactly_once(session: Session, ledgered_here: bool) {
        let state = TempDir::new().unwrap();
        let state = StateDir::from_path(state.path().to_owned());
        let (events, _session_sender, received) = session_in(&session);
        let source = source_over(events, &state);

        let ledgering = source.bill(&btw_turn());
        assert_eq!(ledgering.is_some(), ledgered_here);
        if let Some(ledgering) = ledgering {
            smol::block_on(ledgering);
        }

        let billed: Vec<AgentEvent> = received
            .map(|received| received.try_iter().map(|envelope| envelope.event).collect())
            .unwrap_or_default();
        let ledger = UsageLedger::open(&state).unwrap().lifetime().unwrap();
        let ledgered = ledger
            .by_purpose
            .iter()
            .find(|slice| slice.label == LedgerPurpose::Btw.storage_name());
        if ledgered_here {
            assert!(billed.is_empty());
            let ledgered = ledgered.unwrap();
            assert_eq!(ledgered.turns, 1);
            assert_eq!(ledgered.input, BTW_INPUT);
            assert_eq!(ledger.cost, BTW_COST);
        } else {
            assert!(ledgered.is_none());
            let [
                AgentEvent::ModelUsage {
                    purpose,
                    usage,
                    cost,
                    ..
                },
            ] = &billed[..]
            else {
                panic!("{SPEND_UNHEARD}")
            };
            assert_eq!(*purpose, LedgerPurpose::Btw);
            assert_eq!(usage.input, BTW_INPUT);
            assert_eq!(*cost, Some(BTW_COST));
        }
    }
}
