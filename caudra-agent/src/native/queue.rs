use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_lock::{Mutex as AsyncMutex, MutexGuardArc, OnceCell};
use event_listener::{Event, EventListener};
use flume::{Receiver, Sender};

use crate::session::control::{QueueEntrySnapshot, QueueLane, QueueListing, QueuedMessage};
use crate::session::queue::{QueueReceiver, queue};
use crate::session::session_queue::SessionQueue;
use crate::{AgentInput, PromptAdmission, QueueDelivery, QueueItemId};

/// What a copy's tab asks of its host's queue, as it asked its own.
pub enum QueueAsk {
    Remove(QueueItemId),
    Hold(QueueItemId),
    Release(QueueItemId),
    BeginEdit(QueueItemId),
    CancelEdit(QueueItemId),
    FinishEdit {
        id: QueueItemId,
        message: QueuedMessage,
    },
    /// Moves `id` to `admission`'s lane. [`PromptAdmission::Interrupt`] takes it out of the
    /// queue to replace the running turn, which the host does in one step.
    Admission {
        id: QueueItemId,
        admission: PromptAdmission,
    },
    Move {
        id: QueueItemId,
        up: bool,
    },
    Delivery(QueueDelivery),
    /// A prompt the tab queued, or started, as `id` in what it shows.
    Submit {
        id: QueueItemId,
        input: Box<AgentInput>,
        admission: PromptAdmission,
        /// Whether the tab shows the prompt already, as one it started.
        displayed: bool,
    },
    /// A compaction the tab queued as `id` in what it shows.
    Compact(QueueItemId),
}

impl QueueAsk {
    /// The prompt the ask names, as the tab shows it.
    fn named(&self) -> Option<QueueItemId> {
        match self {
            Self::Remove(id)
            | Self::Hold(id)
            | Self::Release(id)
            | Self::BeginEdit(id)
            | Self::CancelEdit(id)
            | Self::FinishEdit { id, .. }
            | Self::Admission { id, .. }
            | Self::Move { id, .. } => Some(*id),
            Self::Delivery(_) | Self::Submit { .. } | Self::Compact(_) => None,
        }
    }
}

/// The id the host gives a prompt the tab queued, which the tab shows under an id of its own
/// until a listing shows the host's.
#[derive(Clone, Default)]
pub struct HostId(Arc<OnceCell<Option<QueueItemId>>>);

impl HostId {
    /// The host's id for the prompt, `None` once the host refused it or the channel ended
    /// before it answered.
    pub async fn get(&self) -> Option<QueueItemId> {
        *self.0.wait().await
    }

    fn settle(&self, id: Option<QueueItemId>) {
        let _ = self.0.set_blocking(id);
    }

    fn settled(&self) -> bool {
        self.0.is_initialized()
    }
}

/// An edit a copy's tab made to its host's queue, which the copy shows until the host's
/// listings do. Each one lands the same way again on any listing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum QueueEdit {
    Remove(QueueItemId),
    Hold(QueueItemId),
    /// The held prompt `id` waits last in the queue.
    Release(QueueItemId),
    Text {
        id: QueueItemId,
        text: String,
    },
    Lane {
        id: QueueItemId,
        lane: QueueLane,
    },
    /// `id` moved to wait before `before`, or after every waiting prompt when `None`.
    Place {
        id: QueueItemId,
        before: Option<QueueItemId>,
    },
    Delivery(QueueDelivery),
    /// A prompt the tab queued, as it shows it until the host lists its message id.
    Submit(QueueEntrySnapshot),
}

impl QueueEdit {
    fn apply(&self, listing: &mut QueueListing) {
        let entries = &mut listing.entries;
        let position = |entries: &[QueueEntrySnapshot], id: QueueItemId| {
            entries.iter().position(|entry| entry.id == id)
        };
        let waiting_end = |entries: &[QueueEntrySnapshot]| {
            entries
                .iter()
                .position(|entry| entry.lane == QueueLane::Held)
                .unwrap_or(entries.len())
        };
        match self {
            Self::Remove(id) => entries.retain(|entry| entry.id != *id),
            Self::Hold(id) => {
                if let Some(index) = position(entries, *id)
                    && entries[index].lane != QueueLane::Held
                {
                    let mut held = entries.remove(index);
                    held.lane = QueueLane::Held;
                    entries.push(held);
                }
            }
            Self::Release(id) => {
                if let Some(index) = position(entries, *id)
                    && entries[index].lane == QueueLane::Held
                {
                    let mut released = entries.remove(index);
                    released.lane = QueueLane::Queue;
                    let at = waiting_end(entries);
                    entries.insert(at, released);
                }
            }
            Self::Text { id, text } => {
                if let Some(index) = position(entries, *id) {
                    entries[index].summary.clone_from(text);
                }
            }
            Self::Lane { id, lane } => {
                if let Some(index) = position(entries, *id)
                    && entries[index].lane != QueueLane::Held
                {
                    entries[index].lane = lane.clone();
                }
            }
            Self::Place { id, before } => {
                if let Some(index) = position(entries, *id) {
                    let placed = entries.remove(index);
                    let at = before
                        .and_then(|before| position(entries, before))
                        .unwrap_or_else(|| waiting_end(entries));
                    entries.insert(at, placed);
                }
            }
            Self::Delivery(delivery) => listing.delivery = *delivery,
            Self::Submit(entry) => {
                if !self.reflected(listing) {
                    let at = waiting_end(&listing.entries);
                    listing.entries.insert(at, entry.clone());
                }
            }
        }
    }

    /// Whether `listing` shows the edit already, or shows nothing it could still change.
    fn reflected(&self, listing: &QueueListing) -> bool {
        let entries = &listing.entries;
        let entry = |id: &QueueItemId| entries.iter().find(|entry| entry.id == *id);
        match self {
            Self::Remove(id) => entry(id).is_none(),
            Self::Hold(id) => entry(id).is_none_or(|entry| entry.lane == QueueLane::Held),
            Self::Release(id) => entry(id).is_none_or(|entry| entry.lane != QueueLane::Held),
            Self::Text { id, text } => entry(id).is_none_or(|entry| entry.summary == *text),
            Self::Lane { id, lane } => entry(id).is_none_or(|entry| entry.lane == *lane),
            Self::Place { id, before } => entries
                .iter()
                .position(|entry| entry.id == *id)
                .is_none_or(|index| {
                    let next = entries
                        .get(index + 1)
                        .filter(|next| next.lane != QueueLane::Held);
                    next.map(|next| next.id) == *before
                }),
            Self::Delivery(delivery) => listing.delivery == *delivery,
            Self::Submit(submitted) => submitted.message_id.is_some_and(|message_id| {
                entries
                    .iter()
                    .any(|entry| entry.message_id == Some(message_id))
            }),
        }
    }
}

/// What the tab asked, under the token the copy keeps it by.
pub struct Asked {
    pub token: u64,
    pub ask: QueueAsk,
    /// The host's id for the prompt the tab queued that `ask` names, which the channel asks
    /// by in place of the tab's own.
    pub naming: Option<HostId>,
}

/// What a copy tells its tab of the host's queue as the tab shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueNotice {
    /// The queue the tab shows changed.
    Changed,
    /// The host refused one of the tab's edits, which the tab no longer shows.
    Refused,
}

/// The host's queue as a copy shows it: the last listing the host's link sent, with the edits
/// the copy's tab made laid over it until the host's listings show them.
#[derive(Clone)]
pub struct CopiedQueue {
    shown: SessionQueue,
    /// Keeps `shown` open to the tab's prompts, which reach the host's queue as asks.
    _taken: Arc<QueueReceiver>,
    mirror: Arc<Mutex<Mirror>>,
    asks: (Sender<Asked>, Receiver<Asked>),
    /// Tells the channel the tab asked something.
    asked: Arc<Event>,
    /// Held while the asks waiting go out, so whoever sends after them sends behind them.
    flushing: Arc<Mutex<()>>,
    notices: (Sender<QueueNotice>, Receiver<QueueNotice>),
    changing: Arc<AsyncMutex<()>>,
}

#[derive(Default)]
struct Mirror {
    listing: Option<QueueListing>,
    /// How many listings the channel read, its own edits' replies numbered among them.
    read: u64,
    own: Vec<OwnEdit>,
    asked: u64,
    /// The prompts the tab queued, under the ids it shows them by.
    queued: HashMap<QueueItemId, Queued>,
}

/// A prompt the tab queued, asked under `token` as operation `op`.
struct Queued {
    token: u64,
    op: Option<u64>,
    host_id: HostId,
}

struct OwnEdit {
    token: u64,
    edit: QueueEdit,
    op: Option<u64>,
    /// How many listings the channel read before the host's reply to the edit.
    replied_after: Option<u64>,
}

impl Default for CopiedQueue {
    fn default() -> Self {
        let (sender, receiver) = queue();
        Self {
            shown: SessionQueue::new(sender, Arc::default(), Arc::new(|| None)),
            _taken: Arc::new(receiver),
            mirror: Arc::default(),
            asks: flume::unbounded(),
            asked: Arc::default(),
            flushing: Arc::default(),
            notices: flume::unbounded(),
            changing: Arc::default(),
        }
    }
}

impl CopiedQueue {
    /// The queue the tab reads in place of the host's.
    pub fn shown(&self) -> &SessionQueue {
        &self.shown
    }

    pub fn notices(&self) -> &Receiver<QueueNotice> {
        &self.notices.1
    }

    /// What the tab asked, numbered, for the channel to ask of the host in the order asked.
    pub fn asks(&self) -> &Receiver<Asked> {
        &self.asks.1
    }

    /// Wakes once the tab asks something after it was made.
    pub fn listen_asks(&self) -> EventListener {
        self.asked.listen()
    }

    /// Hands `submit` every ask waiting, in the order asked. A caller that sends its own
    /// operation after this returns sends it behind every ask the tab made before.
    pub fn flush_asks(&self, mut submit: impl FnMut(Asked)) {
        let _flushing = self.flushing.lock().unwrap_or_else(PoisonError::into_inner);
        while let Ok(asked) = self.asks.1.try_recv() {
            submit(asked);
        }
    }

    /// Holds the host's listings off while the tab changes what it shows and hands the change
    /// to [`Self::ask_host`], so no listing lands between and shows the queue without it.
    pub fn changing(&self) -> MutexGuardArc<()> {
        self.changing.lock_arc_blocking()
    }

    /// Hands `ask`, which the tab already applied to what it shows, to the channel, and keeps
    /// what it changed over every listing until the host's show it.
    pub fn ask_host(&self, ask: QueueAsk) {
        let edit = self.shown_edit(&ask);
        let mut mirror = self.lock();
        mirror.asked += 1;
        let token = mirror.asked;
        if let Some(edit) = edit {
            mirror.own.push(OwnEdit {
                token,
                edit,
                op: None,
                replied_after: None,
            });
        }
        if let QueueAsk::Submit { id, .. } = &ask {
            mirror.queued.insert(
                *id,
                Queued {
                    token,
                    op: None,
                    host_id: HostId::default(),
                },
            );
        }
        let naming = ask
            .named()
            .and_then(|id| mirror.queued.get(&id))
            .map(|queued| queued.host_id.clone());
        let _ = self.asks.0.send(Asked { token, ask, naming });
        self.asked.notify(usize::MAX);
    }

    fn shown_edit(&self, ask: &QueueAsk) -> Option<QueueEdit> {
        Some(match ask {
            QueueAsk::Remove(id) => QueueEdit::Remove(*id),
            QueueAsk::Hold(id) => QueueEdit::Hold(*id),
            QueueAsk::Release(id) => QueueEdit::Release(*id),
            QueueAsk::FinishEdit { id, message } => QueueEdit::Text {
                id: *id,
                text: message.text.clone(),
            },
            QueueAsk::Admission {
                id,
                admission: PromptAdmission::Interrupt,
            } => QueueEdit::Remove(*id),
            QueueAsk::Admission { id, admission } => QueueEdit::Lane {
                id: *id,
                lane: match admission {
                    PromptAdmission::Queue => QueueLane::Queue,
                    PromptAdmission::Steer => QueueLane::Steer,
                    PromptAdmission::Interrupt => QueueLane::Interrupt,
                },
            },
            QueueAsk::Move { id, .. } => {
                let entries = self.shown.entries();
                let index = entries.iter().position(|entry| entry.id == *id)?;
                QueueEdit::Place {
                    id: *id,
                    before: entries
                        .get(index + 1)
                        .filter(|next| next.lane != QueueLane::Held)
                        .map(|next| next.id),
                }
            }
            QueueAsk::Delivery(delivery) => QueueEdit::Delivery(*delivery),
            QueueAsk::Submit { id, .. } | QueueAsk::Compact(id) => QueueEdit::Submit(
                self.shown
                    .entries()
                    .into_iter()
                    .find(|entry| entry.id == *id)?,
            ),
            QueueAsk::BeginEdit(_) | QueueAsk::CancelEdit(_) => return None,
        })
    }

    /// Asks the host what `token` names through `submit`, which answers the request's
    /// operation id. Its reply cannot be heard before the id is kept.
    pub fn ask<E>(&self, token: u64, submit: impl FnOnce() -> Result<u64, E>) -> Result<(), E> {
        let mut mirror = self.lock();
        let queued = mirror
            .queued
            .values_mut()
            .find(|queued| queued.token == token);
        let op = match submit() {
            Ok(op) => op,
            Err(error) => {
                if let Some(queued) = queued {
                    queued.host_id.settle(None);
                }
                return Err(error);
            }
        };
        if let Some(queued) = queued {
            queued.op = Some(op);
        }
        if let Some(own) = mirror.own.iter_mut().find(|own| own.token == token) {
            own.op = Some(op);
        }
        Ok(())
    }

    /// The channel read the host's reply to `op`, which gave the prompt it queued `admitted`.
    pub fn replied(&self, op: u64, admitted: Option<QueueItemId>) {
        let mut mirror = self.lock();
        let read = mirror.read;
        if let Some(own) = mirror.own.iter_mut().find(|own| own.op == Some(op)) {
            own.replied_after = Some(read);
        }
        if let Some(queued) = mirror.queued.values().find(|queued| queued.op == Some(op)) {
            queued.host_id.settle(admitted);
        }
    }

    /// The channel ended: no prompt the host has yet to answer for gets an id.
    pub fn ended(&self) {
        for queued in self.lock().queued.values() {
            queued.host_id.settle(None);
        }
    }

    /// The channel read a listing, which it hands on under the number this answers.
    pub fn read_listing(&self) -> u64 {
        let mut mirror = self.lock();
        mirror.read += 1;
        mirror.read
    }

    /// Shows the listing the channel read as `number`. An edit stops being laid over the
    /// host's listings once one shows it, or one read after the host's reply to it arrived.
    pub fn install(&self, number: u64, listing: QueueListing) {
        let _changing = self.changing.lock_blocking();
        let mut mirror = self.lock();
        mirror.own.retain(|own| {
            !own.edit.reflected(&listing) && own.replied_after.is_none_or(|after| after >= number)
        });
        let Mirror { own, queued, .. } = &mut *mirror;
        queued.retain(|_, queued| {
            !queued.host_id.settled() || own.iter().any(|own| own.token == queued.token)
        });
        mirror.listing = Some(listing);
        self.show(&mirror);
        let _ = self.notices.0.send(QueueNotice::Changed);
    }

    /// The listing the host sent last, without the tab's own edits, `None` before the first.
    pub fn host_listing(&self) -> Option<QueueListing> {
        self.lock().listing.clone()
    }

    /// The host answered what `token` names, which it refused unless `applied`.
    pub fn answered(&self, token: u64, applied: bool) {
        if applied {
            return;
        }
        let _changing = self.changing.lock_blocking();
        let mut mirror = self.lock();
        mirror.own.retain(|own| own.token != token);
        self.show(&mirror);
        let _ = self.notices.0.send(QueueNotice::Refused);
    }

    fn show(&self, mirror: &Mirror) {
        let mut shown = mirror.listing.clone().unwrap_or(QueueListing {
            revision: 0,
            delivery: QueueDelivery::default(),
            entries: Vec::new(),
        });
        for own in &mirror.own {
            own.edit.apply(&mut shown);
        }
        self.shown.mirror(&shown);
    }

    fn lock(&self) -> MutexGuard<'_, Mirror> {
        self.mirror.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::CaudraId;
    use test_case::test_case;

    use smol::future;

    use super::*;
    use crate::session::control::{QueueAttachments, QueueControl, QueuedMode};
    use crate::session::session_queue::drafted_input;

    const OP: u64 = 9;
    const FIRST: &str = "first";
    const LISTING_LOST: &str = "a copy must show a host prompt as its host listed it";
    const SECOND: &str = "second";
    const EDITED: &str = "edited";
    const ELSEWHERE: &str = "edited on the host's tab";
    const FLICKERED: &str = "an own edit must stay shown over a listing read before its reply";
    const KEPT: &str = "a listing read after the reply must replace an own edit";
    const UNREVERTED: &str = "a refused edit must show the host's queue again";
    const MOVED_TWICE: &str = "a move the listing already shows must not move again";
    const OVERLAID: &str = "a listing showing an own edit must end it, so a later host edit shows";
    const EDIT_KEPT: &str =
        "an edit must end with the listing that clears it unless the tab began it";
    const EDIT_LOST: &str = "an edit the tab began must show over the host's listings";
    const EDIT_REFUSED: &str = "the tab begins an edit of a prompt it shows";
    const UNNAMED: &str =
        "an ask naming a prompt the tab queued must go out under the id the host gave it";
    const NEVER_QUEUED: &str = "an ask naming a prompt the host never queued must name none";
    const ALIAS_KEPT: &str =
        "once a listing shows the host's id, the tab's own must name nothing of the host's";

    fn entry(id: QueueItemId, summary: &str) -> QueueEntrySnapshot {
        QueueEntrySnapshot {
            id,
            message_id: None,
            lane: QueueLane::Queue,
            controller: None,
            summary: summary.to_owned(),
            editing: false,
            mode: None,
            attachments: QueueAttachments::default(),
        }
    }

    fn listing(revision: u64, entries: Vec<QueueEntrySnapshot>) -> QueueListing {
        QueueListing {
            revision,
            delivery: QueueDelivery::Separate,
            entries,
        }
    }

    /// A copy showing the host's `first` then `second` prompt, under `ids`.
    fn hosting(ids: [QueueItemId; 2]) -> CopiedQueue {
        let queue = CopiedQueue::default();
        queue.install(
            queue.read_listing(),
            listing(1, vec![entry(ids[0], FIRST), entry(ids[1], SECOND)]),
        );
        queue
    }

    /// Asks the host `ask` as operation [`OP`], answering the token it went under.
    fn asked(queue: &CopiedQueue, ask: QueueAsk) -> u64 {
        queue.ask_host(ask);
        let Asked { token, .. } = queue.asks().try_recv().unwrap();
        queue.ask(token, || Ok::<_, ()>(OP)).unwrap();
        token
    }

    fn shown(queue: &CopiedQueue) -> Vec<(QueueItemId, String)> {
        queue
            .shown()
            .entries()
            .into_iter()
            .map(|entry| (entry.id, entry.summary))
            .collect()
    }

    fn edit(id: QueueItemId) -> QueueAsk {
        QueueAsk::FinishEdit {
            id,
            message: QueuedMessage {
                text: EDITED.to_owned(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            },
        }
    }

    #[test_case(QueueLane::Queue; "waiting")]
    #[test_case(QueueLane::Held; "held")]
    fn a_copy_shows_a_host_prompt_as_its_host_listed_it(lane: QueueLane) {
        let listed = QueueEntrySnapshot {
            message_id: Some(CaudraId::generate()),
            lane,
            mode: Some(QueuedMode::Plan),
            ..entry(QueueItemId::new(), FIRST)
        };
        let queue = CopiedQueue::default();
        queue.install(queue.read_listing(), listing(1, vec![listed.clone()]));
        assert_eq!(queue.shown().entries(), [listed], "{LISTING_LOST}");
    }

    #[test_case(false ; "a_listing_read_before_the_reply")]
    #[test_case(true ; "a_listing_read_after_the_reply")]
    fn an_own_edit_shows_until_a_listing_read_after_its_reply(after_reply: bool) {
        let ids = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting(ids);
        asked(&queue, edit(ids[0]));
        let before_reply = queue.read_listing();
        queue.replied(OP, None);
        let number = if after_reply {
            queue.read_listing()
        } else {
            before_reply
        };

        queue.install(
            number,
            listing(2, vec![entry(ids[0], ELSEWHERE), entry(ids[1], SECOND)]),
        );

        let (expected, message) = if after_reply {
            (ELSEWHERE, KEPT)
        } else {
            (EDITED, FLICKERED)
        };
        assert_eq!(shown(&queue)[0].1, expected, "{message}");
    }

    #[test]
    fn a_refused_edit_shows_the_hosts_queue_again() {
        let ids = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting(ids);
        queue.shown().sender().remove_id(ids[0]);
        let removal = asked(&queue, QueueAsk::Remove(ids[0]));

        queue.answered(removal, false);

        assert_eq!(shown(&queue)[0].0, ids[0], "{UNREVERTED}");
        assert_eq!(
            queue.notices().try_iter().last(),
            Some(QueueNotice::Refused),
            "{UNREVERTED}"
        );
    }

    /// A takeover takes the prompt out of the host's queue, so the copy keeps it out over the
    /// listings read before the host's reply, as it does a removal.
    #[test]
    fn a_takeover_keeps_the_prompt_out_of_the_listings_before_its_reply() {
        let ids = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting(ids);
        queue.shown().sender().remove_id(ids[0]);
        asked(
            &queue,
            QueueAsk::Admission {
                id: ids[0],
                admission: PromptAdmission::Interrupt,
            },
        );

        queue.install(
            queue.read_listing(),
            listing(2, vec![entry(ids[0], FIRST), entry(ids[1], SECOND)]),
        );

        assert_eq!(shown(&queue), [(ids[1], SECOND.to_owned())], "{FLICKERED}");
    }

    #[test]
    fn a_move_a_listing_already_shows_lands_once() {
        let [first, second] = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting([first, second]);
        queue.shown().sender().move_down(first);
        asked(
            &queue,
            QueueAsk::Move {
                id: first,
                up: false,
            },
        );

        queue.install(
            queue.read_listing(),
            listing(2, vec![entry(second, SECOND), entry(first, FIRST)]),
        );

        let order: Vec<_> = shown(&queue).into_iter().map(|(id, _)| id).collect();
        assert_eq!(order, [second, first], "{MOVED_TWICE}");
    }

    #[test]
    fn a_listing_showing_an_own_edit_ends_it_before_its_reply() {
        let ids = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting(ids);
        asked(&queue, edit(ids[0]));
        queue.install(
            queue.read_listing(),
            listing(2, vec![entry(ids[0], EDITED), entry(ids[1], SECOND)]),
        );

        queue.install(
            queue.read_listing(),
            listing(3, vec![entry(ids[0], ELSEWHERE), entry(ids[1], SECOND)]),
        );

        assert_eq!(shown(&queue)[0].1, ELSEWHERE, "{OVERLAID}");
    }

    /// The tab queues a prompt it shows as `shown`, which goes out as operation [`OP`], then
    /// asks the host to remove it: what the removal goes out naming.
    fn removing_unanswered(queue: &CopiedQueue, shown: QueueItemId) -> Option<HostId> {
        let submit = QueueAsk::Submit {
            id: shown,
            input: Box::new(drafted_input(QueuedMessage {
                text: FIRST.to_owned(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            })),
            admission: PromptAdmission::Queue,
            displayed: false,
        };
        asked(queue, submit);
        queue.ask_host(QueueAsk::Remove(shown));
        queue.asks().try_recv().unwrap().naming
    }

    #[test]
    fn an_ask_naming_a_prompt_the_host_has_yet_to_queue_goes_out_under_the_hosts_id() {
        let [shown, host] = [QueueItemId::new(), QueueItemId::new()];
        let queue = CopiedQueue::default();
        let naming = removing_unanswered(&queue, shown).expect(UNNAMED);
        let early = smol::block_on(future::poll_once(naming.get()));

        queue.replied(OP, Some(host));

        assert_eq!(early, None, "{UNNAMED}");
        assert_eq!(smol::block_on(naming.get()), Some(host), "{UNNAMED}");
    }

    #[test_case(false ; "refused")]
    #[test_case(true ; "channel_ended")]
    fn an_ask_naming_a_prompt_the_host_never_queued_names_none(ended: bool) {
        let queue = CopiedQueue::default();
        let naming = removing_unanswered(&queue, QueueItemId::new()).expect(UNNAMED);

        if ended {
            queue.ended();
        } else {
            queue.replied(OP, None);
        }

        assert_eq!(smol::block_on(naming.get()), None, "{NEVER_QUEUED}");
    }

    #[test]
    fn a_listing_showing_the_hosts_id_ends_the_tabs_own() {
        let [shown, host] = [QueueItemId::new(), QueueItemId::new()];
        let queue = CopiedQueue::default();
        removing_unanswered(&queue, shown);
        queue.replied(OP, Some(host));
        queue.install(queue.read_listing(), listing(1, vec![entry(host, FIRST)]));

        queue.ask_host(QueueAsk::Remove(shown));

        assert!(
            queue.asks().try_recv().unwrap().naming.is_none(),
            "{ALIAS_KEPT}"
        );
    }

    fn editing(queue: &CopiedQueue) -> Vec<bool> {
        queue
            .shown()
            .entries()
            .into_iter()
            .map(|entry| entry.editing)
            .collect()
    }

    fn in_lane(id: QueueItemId, lane: &QueueLane, edited: bool) -> QueueEntrySnapshot {
        QueueEntrySnapshot {
            lane: lane.clone(),
            editing: edited,
            ..entry(id, FIRST)
        }
    }

    /// An edit another controller began shows while the host lists it, and ends with the
    /// listing that no longer does: the copy never keeps it as its own.
    #[test_case(QueueLane::Queue ; "waiting")]
    #[test_case(QueueLane::Held ; "held")]
    fn an_edit_begun_elsewhere_ends_with_the_listing_that_clears_it(lane: QueueLane) {
        let id = QueueItemId::new();
        let queue = CopiedQueue::default();
        queue.install(
            queue.read_listing(),
            listing(1, vec![in_lane(id, &lane, true)]),
        );
        let flagged = editing(&queue);

        queue.install(
            queue.read_listing(),
            listing(2, vec![in_lane(id, &lane, false)]),
        );

        assert_eq!(flagged, [true]);
        assert_eq!(editing(&queue), [false], "{EDIT_KEPT}");
    }

    /// An edit the tab began shows over every listing until the tab ends it.
    #[test_case(QueueLane::Queue ; "waiting")]
    #[test_case(QueueLane::Held ; "held")]
    fn an_edit_begun_here_shows_over_a_listing_that_does_not_flag_it(lane: QueueLane) {
        let id = QueueItemId::new();
        let queue = CopiedQueue::default();
        queue.install(
            queue.read_listing(),
            listing(1, vec![in_lane(id, &lane, false)]),
        );
        queue.shown().begin_edit(id).expect(EDIT_REFUSED);

        queue.install(
            queue.read_listing(),
            listing(2, vec![in_lane(id, &lane, false)]),
        );
        let begun = editing(&queue);
        queue.shown().cancel_edit(id);
        queue.install(
            queue.read_listing(),
            listing(3, vec![in_lane(id, &lane, false)]),
        );

        assert_eq!(begun, [true], "{EDIT_LOST}");
        assert_eq!(editing(&queue), [false], "{EDIT_KEPT}");
    }
}
