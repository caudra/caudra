use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use caudra_agent::peers::setup::{Screening, SetupFacts, SetupLine, check};
use caudra_agent::peers::{
    AssignedWork, ChannelPage, ChannelSummary, HeldReview, HistoryVersion, MAX_HISTORY_PAGE,
    ManagedWork, PeerDecision, PeerDecisionResult, PeerDescriptor, PeerHost, PeerReviewToken,
    PeerStatus, PeerSummary, PolicyHold, RELEASE_TIMED_OUT, RELEASE_UNSAVED_EDITS, ReleaseRequest,
    ReleaseStep, ReleaseWhen, SkippedWork, UNKNOWN_SESSION, WorkAction, WorkGroup, handle_address,
    literal,
};
use caudra_agent::session::control::{
    ControlError, ControlReply, Departed, Leave, SessionCommand, VacateRequest, Verdict,
    WorkspaceRebindTarget,
};
use caudra_agent::session::peer_steward::PeerNotice;
use caudra_agent::session::persist::SaveAcknowledgment;
use caudra_agent::session::scheduler::AutomaticInput;
use caudra_agent::worktree::counterpart;
use caudra_config::{Feature, InboundPolicy};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{SessionDatabase, SessionLease};
use caudra_terminal_host::status::{PaneShell, PaneState};
#[cfg(test)]
use flume::RecvTimeoutError;
use flume::{Receiver, TryRecvError};
use smol::Task;
use tracing::{debug, warn};

use super::{
    EventLoop, SessionRuntime, SessionStatus, SessionTransition, SpawnCtx, VacateAsk,
    cwd_change_blocker, let_go_off_loop, remove_tab,
};
use crate::AppSession;
use crate::agent::{Answer, FollowedPeer};
use crate::app::step::{RESERVATION_ABANDONED, Step};
use crate::app::{App, ResetReservation};
use crate::components::automation_inspector::REREAD_EVERY;
use crate::components::command::SourceValue;
use crate::components::command::grammar::Source;
use crate::components::command::words::{
    ACCEPT_ARG, APPROVE_ARG, AUTO_ARG, BROADCAST_ARG, CANCEL_ARG, HELP_ARG, HOLD_ARG, INBOUND_ARG,
    JOIN_ARG, LEAVE_ARG, OFF_ARG, ON_ARG, PAUSE_ARG, REFUSE_ARG, REJECT_ARG, RETRY_ARG,
    SUBSCRIBE_ARG, UNSUBSCRIBE_ARG,
};
use crate::components::peer_manager::{
    HISTORY_POLL, PageRequest, PeerManager, PeerView, SubscriptionChange,
};
use crate::components::{Action, DisplayMessage, DisplayRole, ExitRequest, Status};
use crate::repaint::Dirty;

const UNAVAILABLE: &str = "Agent messaging is unavailable for this runtime";
const REVIEW_REQUIRED: &str =
    "Message review expired or was not opened; run /messages and open that message's review";
const MESSAGES_HELP: &str = "Usage: /messages [help | approve ID | reject ID | inbound auto|accept|hold|refuse]\nRun /messages to open the Held messages view. Enter opens one message's review before approval or rejection. Approval accepts that message, not its requested tool actions, and can start a billable model turn. Inbound policy applies to this session and cannot relax project restrictions. Pending messages are live-only and expire when the runtime closes.";
const LOAD_STOPPED: &str = "Peer messaging stopped before returning a result";
const MODAL_BLOCKED: &str = "Finish the pending session review before opening the peer manager";
const QUEUED: &str = "Message queued for the next safe boundary; an idle session may start after closing the manager";
const REJECTED: &str = "Message rejected and removed from the live inbox";
const TOPICS_HELP: &str = "Usage: /topics [help | subscribe PATTERN... | unsubscribe PATTERN... | broadcast on|off]\nRun /topics to browse stored topic messages in the peer manager, where s subscribes to the selected topic and p edits this session's subscriptions. A topic is a dot-separated name such as ci.failures. In a pattern, * matches one segment and a final ** matches one or more. Subscriptions decide which publications reach this session, up to 16 patterns. Broadcasts reach only sessions that turn them on. The inbound policy still decides whether each message is delivered, held, or refused. Subscriptions are kept with the session and restored when it resumes.";
const TOPICS_LABEL: &str = "Peer topics: ";
const NO_TOPICS: &str = "No peer topic subscriptions";
const BROADCASTS_ON: &str = "broadcasts on";
const BROADCASTS_OFF: &str = "broadcasts off";
const SUMMARY_SEPARATOR: &str = " · ";
const GROUPS_HELP: &str = "Usage: /groups [help | join GROUP | leave GROUP | retry WORK | pause WORK | cancel WORK]\nRun /groups to list the consumer groups, the ones this session takes work from, the queued work its inbound policy skips, and the work it holds. A consumer group hands each publication on its topics to one member as a work item, which that member's agent must report completed, retryable, or failed. Create and change groups with caudra message group. A member takes queued work while it idles, but only work its inbound policy would deliver automatically; leaving stops new work but keeps the item it holds. retry queues a paused, failed, or cancelled item again, which may repeat effects of its earlier attempts; pause holds a queued item; cancel gives up on an item no member is working on. Memberships are kept with the session and restored when it resumes.";
const GROUPS_BUSY: &str = "The previous /groups command is still running";
const NO_GROUPS: &str = "No consumer groups; create one with caudra message group create";
const MEMBER_MARK: &str = "* ";
const NON_MEMBER_MARK: &str = "  ";
const GROUP_PAUSED: &str = " · paused";
const MEMBERS_LEGEND: &str = "* marks a group this session takes work from";
const MISSING_GROUPS: &str = "Joined groups that no longer exist: ";
const NO_OWNED_WORK: &str = "This session holds no work";
const OWNED_WORK: &str = "Work this session holds:";
const WORK_INDENT: &str = "  ";
const RETRY_REPEATS: &str = "Earlier attempts may already have had effects; the next member repeats the work from the start";
const JOINED: &str = "Joined consumer group ";
pub(super) const LEFT: &str = "Left consumer group ";
pub(super) const INBOUND_SET: &str = "Inbound peer policy for this session:";
const SKIPS: &str = "skips ";
const SKIPPED_HELD: &str = "under the inbound policy";
const SKIPPED_SCRIPTS: &str = "from scripts";
const AUTO_SKIPS_WORK: &str = "Inbound auto takes consumer-group work only from agent sessions, so work from scripts waits for a member under accept. Run /messages inbound accept to take it here";
const HELD_SKIPS_WORK: &str = "Inbound hold and refuse take no consumer-group work, so it waits for other members. Run /messages inbound accept or auto to take it here";
const RELEASE_WAITS: &str =
    "The web server asked to move this session to it. It closes here when the current turn ends.";
const RELEASE_NOW: &str =
    "The web server is moving this session to it. It closes here once the current turn stops.";
const RELEASE_ABANDONED: &str = "The move to the server gave up, so this session stays open here.";
const TAKEN_OVER: &str = "Moved to the web server:";
const RELEASE_KEPT: &str = "This session stays open here, as the move to the server was refused:";
pub(super) const RELEASE_JOINED: &str =
    "The session already runs on the server, so this terminal has nothing to move";
pub(super) const RELEASE_TRANSITION: &str =
    "A sandbox transfer or workspace change is under way in this terminal";
const RELEASE_WRITER_GONE: &str = "The session store stopped before the session was saved";
const RELEASE_RESET_TIMED_OUT: &str =
    "A new session to take this tab's place could not be reserved in time";
const RELEASE_RESET_GONE: &str = "Reserving a new session to take this tab's place stopped";
const RELEASE_UNREPLACED: &str = "No new session was reserved to take this tab's place";
const VACATED: &str = "Closed so its worktree could be removed:";
const MOVED_OUT: &str = "Its worktree is being removed, so this session moved to";
const VACATE_SAVE_TIMED_OUT: &str =
    "The session did not save in time, so its worktree is not removed";
const VACATE_ONLY_TAB: &str = "The worktree is not removed, because closing this tab would leave the terminal with no open tab";
/// The longest a session letting go of its only tab waits for the fresh
/// session that takes its place.
const RELEASE_RESET_LIMIT: Duration = Duration::from_secs(2);

pub(super) struct PeerRegistration {
    session: FollowedPeer,
    reviewed: HashMap<String, PeerReviewToken>,
    /// What the tab asked of its host's registration, in the order asked, until the host answers.
    asking: Vec<Asking>,
    held_count: usize,
    discovery: Option<Load<u64, Vec<PeerSummary>>>,
    setup: Option<Load<u64, Vec<SetupLine>>>,
    history: HistoryLoads,
    work_facts: WorkFacts,
    online: OnlineSessions,
    catch_up: Option<Task<()>>,
    group_command: Option<Load<(), String>>,
    /// The descriptor as the tab last saw it, so a change of its controls voids the reviews.
    seen: PeerDescriptor,
}

/// One answer a worker owes the open manager, keyed by the opening and the
/// question asked, so an answer to anything else is never taken.
struct Load<K, T> {
    key: K,
    receiver: Receiver<Result<T, String>>,
    _task: Task<()>,
}

impl<K, T: Send + 'static> Load<K, T> {
    fn start(key: K, work: impl Future<Output = Result<T, String>> + Send + 'static) -> Self {
        let (sender, receiver) = flume::bounded(1);
        Self {
            key,
            receiver,
            _task: smol::spawn(async move {
                let _ = sender.try_send(work.await);
            }),
        }
    }
}

/// The key and answer of `load` once it came, else the asking it stays.
fn land<K, T>(
    load: Load<K, T>,
    asking: fn(Load<K, T>) -> Asking,
) -> Result<(K, Result<T, String>), Asking> {
    let result = match load.receiver.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return Err(asking(load)),
        Err(TryRecvError::Disconnected) => Err(LOAD_STOPPED.into()),
    };
    Ok((load.key, result))
}

/// What a remote tab asked of its host's registration, keyed by what it does once answered.
enum Asking {
    Review(Load<(), HeldReview>),
    Decision(Load<(), PeerDecisionResult>),
    Inbound(Load<InboundPolicy, ()>),
    /// A change of subscriptions, keyed by the summary it shows once made.
    Subscriptions(Load<String, ()>),
    Leave(Load<String, ()>),
}

/// What a registration answered at once, or the load that waits on its host's answer.
fn answered<K, T: Send + 'static>(
    answer: Answer<T>,
    key: K,
    asking: impl FnOnce(Load<K, T>) -> Asking,
) -> Result<Result<T, String>, Asking> {
    match answer {
        Answer::Now(result) => Ok(result),
        Answer::Later(later) => Err(asking(Load::start(key, later))),
    }
}

/// What the Messages view waits on: a version poll, a channel list, and a
/// page, at most one of each. A history change does not restart a load; the
/// view asks again once it lands.
#[derive(Default)]
struct HistoryLoads {
    version: Option<Load<u64, HistoryVersion>>,
    polled: Option<(u64, Instant)>,
    channels: Option<Load<u64, Vec<ChannelSummary>>>,
    page: Option<Load<(u64, PageRequest), ChannelPage>>,
}

/// A version poll's answer: the version and the work the history then had, or nothing when the
/// version has not moved since the last answer.
type WorkPoll = Option<(HistoryVersion, Vec<AssignedWork>)>;

/// The work the history says this session holds or paused, for its automations.
#[derive(Default)]
struct WorkFacts {
    load: Option<Load<(), WorkPoll>>,
    polled: Option<Instant>,
    version: Option<HistoryVersion>,
}

impl WorkFacts {
    /// Asks again at once, dropping a load that may have read the history before a report.
    fn restart(&mut self) {
        self.load = None;
        self.polled = None;
    }
}

/// The sessions the live directory lists, by id, read for the automation inspector's online
/// marks while it is open.
#[derive(Default)]
struct OnlineSessions {
    load: Option<Load<(), HashSet<String>>>,
    polled: Option<Instant>,
}

impl PeerRegistration {
    fn new(session: FollowedPeer) -> Self {
        let mut registration = Self {
            seen: session.descriptor(),
            session,
            reviewed: HashMap::new(),
            asking: Vec::new(),
            held_count: 0,
            discovery: None,
            setup: None,
            history: HistoryLoads::default(),
            work_facts: WorkFacts::default(),
            online: OnlineSessions::default(),
            catch_up: None,
            group_command: None,
        };
        registration.catch_up();
        registration
    }

    /// Offers the newest unseen message on each subscribed topic; they ride
    /// along with the next turn without starting one.
    fn catch_up(&mut self) {
        let catching_up = self.session.catch_up();
        self.catch_up = Some(smol::spawn(async move {
            if let Err(error) = catching_up.await {
                warn!(%error, "peer message catch-up failed");
            }
        }));
    }

    fn discover(&mut self, generation: u64) -> bool {
        if self
            .discovery
            .as_ref()
            .is_some_and(|discovery| discovery.key == generation)
        {
            return false;
        }
        self.discovery = Some(Load::start(generation, self.session.list_named()));
        true
    }

    /// Runs the messaging setup check on where this session's mail goes,
    /// with the rest of the facts `app` knows.
    fn check_setup(&mut self, generation: u64, app: &App) {
        let Some(reaching) = self.session.hub_reach() else {
            self.setup = None;
            return;
        };
        let screening = app.permissions.decisions().map(|decisions| {
            let config = decisions.config();
            Screening {
                engine: config
                    .endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.name.clone()),
                mode: config.features.content_screening.clone(),
            }
        });
        let (messaging, serve) = (
            app.features.enabled(Feature::AgentMessaging),
            app.features.enabled(Feature::Serve),
        );
        self.setup = Some(Load::start(generation, async move {
            let facts = SetupFacts {
                messaging,
                serve,
                mail_service: None,
                hub: reaching.await,
                screening,
                push: None,
            };
            Ok(check(&facts))
        }));
    }

    fn sync_manager(&mut self, app: &mut App) -> Dirty {
        let manager = &mut app.peer_manager;
        let generation = manager.is_open().then(|| manager.generation());
        let mut dirty = Dirty::NO;
        if let Some((_, result)) = poll_load(&mut self.discovery, generation.as_ref()) {
            manager.set_sessions(result);
            dirty = Dirty::YES;
        }
        if let Some((_, result)) = poll_load(&mut self.setup, generation.as_ref()) {
            manager.set_setup(result);
            dirty = Dirty::YES;
        }
        if generation.is_some() {
            match self.session.inbox_snapshot() {
                Ok(snapshot) => {
                    self.reviewed.retain(|id, _| {
                        snapshot
                            .messages
                            .iter()
                            .any(|message| &message.message_id == id)
                    });
                    dirty |= Dirty::from(manager.update_inbox(snapshot));
                }
                Err(error) => {
                    manager.set_error(error);
                    dirty = Dirty::YES;
                }
            }
            dirty |= Dirty::from(manager.update_controls(self.session.controls()));
            dirty |= Dirty::from(manager.update_messaging_name(self.session.handle()));
        }
        dirty |= self.sync_history(manager, generation);
        dirty
    }

    /// Hands the Messages view whatever its loads answered, then asks for
    /// what it still waits on. The version is polled every `HISTORY_POLL`.
    fn sync_history(&mut self, manager: &mut PeerManager, generation: Option<u64>) -> Dirty {
        let visible = generation.filter(|_| manager.history_visible());
        let loads = &mut self.history;
        let mut dirty = Dirty::NO;
        if let Some((_, result)) = poll_load(&mut loads.version, visible.as_ref()) {
            dirty |= Dirty::from(manager.set_history_version(result));
        }
        let channels = generation.filter(|_| manager.wanted_channels());
        if let Some((_, result)) = poll_load(&mut loads.channels, channels.as_ref()) {
            manager.set_channels(result);
            dirty = Dirty::YES;
        }
        let page = generation.zip(manager.wanted_page().cloned());
        if let Some(((_, request), result)) = poll_load(&mut loads.page, page.as_ref()) {
            manager.set_page(request, result);
            dirty = Dirty::YES;
        }
        let now = Instant::now();
        if let Some(generation) = visible
            && loads.version.is_none()
            && poll_due(loads.polled, generation, now)
        {
            loads.polled = Some((generation, now));
            loads.version = Some(Load::start(generation, self.session.history_version()));
        }
        manager.set_history_polling(loads.version.is_some());
        ensure_load(
            &mut loads.channels,
            generation.filter(|_| manager.wanted_channels()),
            |_| self.session.message_channels(),
        );
        ensure_load(
            &mut loads.page,
            generation.zip(manager.wanted_page().cloned()),
            |(_, request)| {
                self.session.channel_messages(
                    request.channel.clone(),
                    request.thread,
                    request.before,
                    MAX_HISTORY_PAGE,
                )
            },
        );
        dirty
    }

    /// Hands an open automation inspector the sessions the live directory lists, read again
    /// every `REREAD_EVERY` while it stays open, and at once when it opens again.
    fn sync_online(&mut self, app: &mut App) {
        let online = &mut self.online;
        if !app.automation_inspector_open() {
            *online = OnlineSessions::default();
            return;
        }
        match poll_load(&mut online.load, Some(&())) {
            Some((_, Ok(sessions))) => app.set_automation_online(sessions),
            Some((_, Err(error))) => {
                debug!(session = %self.session.session_id(), %error, "live peer directory not read");
            }
            None => {}
        }
        let now = Instant::now();
        if online.load.is_some()
            || online
                .polled
                .is_some_and(|at| now.saturating_duration_since(at) < REREAD_EVERY)
        {
            return;
        }
        online.polled = Some(now);
        let listing = self.session.list();
        online.load = Some(Load::start((), async move {
            let peers = listing.await?;
            Ok(peers
                .into_iter()
                .map(|peer| peer.session_id.to_string())
                .collect())
        }));
    }
}

/// The answer to `wanted`, once it has come. A load that asked anything else
/// is dropped, which cancels it.
fn poll_load<K: PartialEq, T>(
    pending: &mut Option<Load<K, T>>,
    wanted: Option<&K>,
) -> Option<(K, Result<T, String>)> {
    let load = pending.as_ref()?;
    if wanted != Some(&load.key) {
        *pending = None;
        return None;
    }
    let result = match load.receiver.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Err(LOAD_STOPPED.into()),
    };
    pending.take().map(|load| (load.key, result))
}

/// Starts `work` for `wanted` unless a load already asks it, and drops a load
/// nothing wants.
fn ensure_load<K, T, F>(
    pending: &mut Option<Load<K, T>>,
    wanted: Option<K>,
    work: impl FnOnce(&K) -> F,
) where
    K: PartialEq,
    T: Send + 'static,
    F: Future<Output = Result<T, String>> + Send + 'static,
{
    match wanted {
        None => *pending = None,
        Some(key) if pending.as_ref().is_none_or(|load| load.key != key) => {
            let work = work(&key);
            *pending = Some(Load::start(key, work));
        }
        Some(_) => {}
    }
}

/// Whether the history version is due a poll: at once in a new opening of
/// the manager, then once every `HISTORY_POLL`.
fn poll_due(polled: Option<(u64, Instant)>, generation: u64, now: Instant) -> bool {
    polled.is_none_or(|(opening, at)| {
        opening != generation || now.saturating_duration_since(at) >= HISTORY_POLL
    })
}

fn same_controls(left: &PeerDescriptor, right: &PeerDescriptor) -> bool {
    left.session_id == right.session_id
        && left.cwd == right.cwd
        && left.mode == right.mode
        && left.permission_mode == right.permission_mode
        && left.inbound == right.inbound
        && left.blocked == right.blocked
}

/// Whether the session lists what it does, by its own workspace binding. One
/// on a remote workspace lists nothing, but one bound to a sandbox does: its
/// TUI runs here, and only this user's own processes read the list. A
/// session with no remote binding lists unless its TUI works on a remote
/// workspace.
fn lists_status(app: &App) -> bool {
    match app
        .state
        .session
        .workspace_binding()
        .filter(|binding| !binding.is_local())
    {
        Some(binding) => binding.sandbox_record().is_some(),
        None => app.workspace_session.is_none(),
    }
}

/// What `app`'s session tells the other processes it does: `state`, its
/// running subagents and `shells`, and the list its main agent committed,
/// never a subagent's.
fn peer_status(app: &App, state: PaneState, shells: Vec<PaneShell>) -> PeerStatus {
    PeerStatus::new(state, app.running_subagents(), shells)
        .with_todos(app.chats[0].committed_todos())
}

fn peer_blocked(app: &App) -> bool {
    app.automatic_wakes_suppressed
        || app.background_delivery.retry_pending(Instant::now())
        || app.cancelling_run.is_some()
        || app.awaiting_input()
        || app.lifecycle_blocker().is_some()
        || app.holds_recovery_text()
        || app.sandbox_network_dispatch_blocker().is_some()
        || app.state.session.meta.pending_revert.is_some()
        || app.exit_request != ExitRequest::None
        || matches!(app.status, Status::Error { .. })
}

pub(super) fn decision_notice(result: &PeerDecisionResult) -> &'static str {
    match result {
        PeerDecisionResult::Queued => QUEUED,
        PeerDecisionResult::Rejected => REJECTED,
    }
}

impl SessionRuntime {
    pub(super) fn capture_peer_review(&mut self) {
        if let Some(peer) = &mut self.peer
            && let Some((id, token)) = self.app.peer_manager.reviewed_message()
        {
            peer.reviewed.insert(id.to_owned(), token.clone());
        }
    }

    pub(super) fn display_status(&self) -> SessionStatus {
        if self.holds_peer_messages() {
            SessionStatus::NeedsInput
        } else {
            SessionStatus::of(&self.app)
        }
    }

    /// Held peer messages wait on a person to approve or reject them.
    pub(super) fn holds_peer_messages(&self) -> bool {
        self.peer.as_ref().is_some_and(|peer| peer.held_count > 0)
    }

    /// Peer messages or offered group work wait to be claimed; held messages do not.
    pub(super) fn peer_work_pending(&self) -> bool {
        self.peer
            .as_ref()
            .is_some_and(|peer| peer.session.has_pending())
    }

    /// The session's `@name`, absent while messaging is off.
    pub(super) fn messaging_name(&self) -> Option<String> {
        self.peer
            .as_ref()
            .and_then(|peer| peer.session.handle())
            .map(|handle| handle_address(&handle))
    }

    /// Hands the automations the consumer groups the registration has now, the paused work
    /// once the history changed, and the sessions the live directory lists to an open
    /// inspector; none of these while messaging is off. Version polls go out every
    /// `HISTORY_POLL`, off the loop.
    pub(super) fn sync_peer_facts(&mut self) {
        let Some(peer) = &mut self.peer else {
            self.app.clear_automation_peer_facts();
            return;
        };
        self.app.set_automation_groups(peer.session.groups());
        peer.sync_online(&mut self.app);
        let facts = &mut peer.work_facts;
        match poll_load(&mut facts.load, Some(&())) {
            Some((_, Ok(Some((version, work))))) => {
                facts.version = Some(version);
                self.app.set_automation_paused_work(&work);
            }
            Some((_, Err(error))) => {
                debug!(session = %peer.session.session_id(), %error, "group work facts not loaded");
            }
            Some((_, Ok(None))) | None => {}
        }
        let now = Instant::now();
        if facts.load.is_some()
            || facts
                .polled
                .is_some_and(|at| now.saturating_duration_since(at) < HISTORY_POLL)
        {
            return;
        }
        facts.polled = Some(now);
        let (session, seen) = (peer.session.clone(), facts.version.clone());
        facts.load = Some(Load::start((), async move {
            let version = session.history_version().await?;
            if seen.as_ref() == Some(&version) {
                return Ok(None);
            }
            Ok(Some((version, session.owned_work().await?)))
        }));
    }

    /// Whether a restore holds the session's workspace, run by the tab or by its runtime.
    pub(super) fn restoring(&self) -> bool {
        !self.restore_transitions.is_empty()
            || self.runtime_restore.strong_count() > 0
            || matches!(self.app.step, Some(Step::RestoreReserving { .. }))
    }

    fn peer_blocked(&self) -> bool {
        peer_blocked(&self.app) || self.restoring()
    }

    /// Tells the session's runtime what only the tab knows of whether its peer may take
    /// messages and work: blocked while the app or a `transition` holds it, `paused` by the
    /// loop, a dialog, or the tab's own scheduler.
    fn publish_peer_hold(&self, transition: bool, paused: bool) {
        self.handles.hold_peer(
            &self.app.peer_hold,
            self.peer_blocked() || transition,
            paused || self.app.has_modal_overlay() || !self.admits(AutomaticInput::Peer),
        );
    }

    /// Registers the session's peer again where its runtime closed it, and follows it.
    pub(super) fn install_peer(&mut self) {
        self.handles.peer().open();
        self.follow_peer();
    }

    /// Closes the session's peer, keeping its controls in the session's record.
    pub(super) fn close_peer(&mut self) {
        if let Some(peer) = self.handles.peer().close()
            && peer.session_id() == self.id()
        {
            self.app.automatic_wakes_suppressed |= peer.wakes_suppressed();
            let mut meta = self.app.state.session.meta.clone();
            meta.peer_controls = Some(peer.controls());
            AppSession::checkpoint(
                &mut self.app.state.session,
                None,
                meta,
                self.app.state.token_usage,
            );
            self.app.checkpoint_now();
        }
        self.peer = None;
        self.app.peer_manager.close();
    }

    /// Follows the registration the session's runtime keeps: a new one starts the tab's view
    /// of it afresh, and what went wrong registering it shows.
    fn follow_peer(&mut self) {
        let current = self.handles.followed_peer();
        match (&mut self.peer, current) {
            (Some(peer), Some(current)) if peer.session.same_registration(&current) => {
                peer.session = current;
            }
            (None, None) => {}
            (peer, current) => {
                if peer.is_some() {
                    self.app.peer_manager.close();
                }
                *peer = current.map(PeerRegistration::new);
            }
        }
        for notice in self.handles.peer().take_notices() {
            match notice {
                PeerNotice::Unregistered(error) => {
                    self.app.flash(format!("{UNAVAILABLE}: {error}"))
                }
                PeerNotice::Unnamed(error) => self.peer_notice(error),
            }
        }
    }

    fn sync_peer(&mut self, transition: bool, paused: bool) -> Dirty {
        self.publish_peer_hold(transition, paused);
        self.follow_peer();
        let Some(peer) = &mut self.peer else {
            return Dirty::NO;
        };
        let descriptor = peer.session.descriptor();
        if !same_controls(&peer.seen, &descriptor) {
            peer.reviewed.clear();
        }
        peer.seen = descriptor;
        let dirty = peer.sync_manager(&mut self.app);
        let held_count = peer.session.held_count();
        if held_count == peer.held_count {
            return dirty;
        }
        let arrivals = held_count > peer.held_count;
        peer.held_count = held_count;
        if arrivals && !self.app.peer_manager.is_open() {
            self.app.main_chat().push(DisplayMessage::new(
                DisplayRole::Notice,
                format!(
                    "{held_count} peer message(s) held; /messages to inspect and approve or reject"
                ),
            ));
        }
        Dirty::YES
    }

    /// Offers the slash palette what this session's registration holds for
    /// a `/messages`, `/topics`, or `/groups` slot that asks.
    fn offer_peer_completions(&mut self) -> Dirty {
        let Some(source) = self.app.command_palette.wanted() else {
            return Dirty::NO;
        };
        let peer = self.peer.as_ref();
        let words: Vec<String> = match source {
            Source::PeerReviewed => peer.map(|peer| peer.reviewed.keys().cloned().collect()),
            Source::PeerTopics => peer.map(|peer| peer.session.controls().topics),
            Source::PeerJoinedGroups => peer.map(|peer| peer.session.controls().groups),
            _ => return Dirty::NO,
        }
        .unwrap_or_default();
        let values = words
            .into_iter()
            .map(|word| SourceValue::new(word, ""))
            .collect();
        self.app.command_palette.provide(source, values);
        Dirty::YES
    }

    fn peer_notice(&mut self, text: String) {
        self.app
            .main_chat()
            .push(DisplayMessage::new(DisplayRole::Notice, text));
    }

    /// Tells the peer host what the session does, under its current id: a
    /// new id lists anew, so a session left behind is no longer listed.
    fn report_presence(&mut self, host: &PeerHost) {
        if self.lease.is_private() || !lists_status(&self.app) {
            self.presence = None;
            return;
        }
        let id = self.id();
        if self
            .presence
            .as_ref()
            .is_none_or(|presence| presence.session_id() != id)
        {
            self.presence = None;
            self.presence = host
                .show(id)
                .inspect_err(|error| warn!(%error, session = %id, "session not listed"))
                .ok();
        }
        if self.presence.is_none() {
            return;
        }
        let shells = self.app.session_tasks().map_or_else(Vec::new, |tasks| {
            tasks.shells_snapshot().running(tasks.snapshot().cards())
        });
        let status = peer_status(&self.app, self.pane_status().state, shells);
        if let Some(presence) = &mut self.presence {
            presence.report(status);
        }
    }

    /// Finishes what the tab asked of its host's registration and the host answered since.
    fn finish_peer_asks(&mut self) -> Dirty {
        let Some(peer) = &mut self.peer else {
            return Dirty::NO;
        };
        let mut dirty = Dirty::NO;
        for asking in mem::take(&mut peer.asking) {
            let finished = match asking {
                Asking::Review(load) => {
                    land(load, Asking::Review).map(|((), review)| self.finish_review(review))
                }
                Asking::Decision(load) => {
                    land(load, Asking::Decision).map(|((), result)| self.finish_decision(result))
                }
                Asking::Inbound(load) => land(load, Asking::Inbound)
                    .map(|(policy, result)| self.finish_inbound(&policy, result)),
                Asking::Subscriptions(load) => land(load, Asking::Subscriptions)
                    .map(|(summary, result)| self.finish_subscriptions(result.map(|()| summary))),
                Asking::Leave(load) => land(load, Asking::Leave)
                    .map(|(group, result)| self.finish_leave(&group, result)),
            };
            match (finished, &mut self.peer) {
                (Ok(()), _) => dirty = Dirty::YES,
                (Err(asking), Some(peer)) => peer.asking.push(asking),
                (Err(_), None) => {}
            }
        }
        dirty
    }

    fn sync_peer_manager(&mut self) {
        if let Some(peer) = &mut self.peer {
            let _ = peer.sync_manager(&mut self.app);
        }
    }

    fn finish_review(&mut self, review: Result<HeldReview, String>) {
        if self.app.peer_manager.is_open() {
            self.app.peer_manager.set_review(review);
        }
    }

    fn finish_decision(&mut self, result: Result<PeerDecisionResult, String>) {
        if self.app.peer_manager.is_open() {
            self.app.peer_manager.finish_decision(result);
            self.sync_peer_manager();
        } else {
            self.app.flash(match result {
                Ok(result) => decision_notice(&result).into(),
                Err(error) => error,
            });
        }
    }

    fn finish_inbound(&mut self, policy: &InboundPolicy, result: Result<(), String>) {
        if result.is_ok()
            && let Some(peer) = &mut self.peer
        {
            peer.reviewed.clear();
        }
        if self.app.peer_manager.is_open() {
            self.app.peer_manager.finish_policy(result);
            self.sync_peer_manager();
        } else {
            self.app.flash(match result {
                Ok(()) => format!("{INBOUND_SET} {policy:?}"),
                Err(error) => error,
            });
        }
    }

    /// Shows what a change of subscriptions made, the summary of the set it made, then offers
    /// what the new set has missed.
    fn finish_subscriptions(&mut self, result: Result<String, String>) {
        if result.is_ok()
            && let Some(peer) = &mut self.peer
        {
            peer.catch_up();
        }
        if self.app.peer_manager.is_open() {
            self.app.peer_manager.finish_subscriptions(result);
            self.sync_peer_manager();
            return;
        }
        match result {
            Ok(summary) => self.peer_notice(summary),
            Err(error) => self.app.flash(error),
        }
    }

    fn finish_leave(&mut self, group: &str, result: Result<(), String>) {
        match result {
            Ok(()) => self.peer_notice(format!("{LEFT}{group}")),
            Err(error) => self.app.flash(error),
        }
    }

    /// Warns, once registered, when this session's inbound policy keeps it
    /// from some work of the consumer groups its launch joined.
    pub(super) fn warn_joined_groups(&mut self) {
        let warning = self
            .peer
            .as_ref()
            .and_then(|peer| skip_warning(&peer.session.descriptor().inbound));
        if let Some(warning) = warning {
            self.peer_notice(warning.to_owned());
        }
    }
}

impl EventLoop<'_> {
    pub(super) fn report_presences(&mut self) {
        let Some(host) = self.ctx.status_host.clone() else {
            return;
        };
        for runtime in &mut self.sessions {
            runtime.report_presence(&host);
        }
    }

    pub(super) fn sync_peers(&mut self) -> Dirty {
        let hosts_peers = self.ctx.peer_host.is_some();
        let transition = self.relocation.is_some()
            || self.sandbox.is_some()
            || self.sandbox_control.is_some()
            || !self.sandbox_holds.is_empty()
            || self.sandbox_reserving.is_some()
            || self.relocation_reserving.is_some()
            || self.sessions.iter().any(SessionRuntime::reserving)
            || self.sessions.iter().any(SessionRuntime::restoring);
        let paused = self.peer_runs_paused();
        let mut dirty = Dirty::NO;
        for runtime in &mut self.sessions {
            if hosts_peers || !runtime.app.runtime_in_process {
                dirty |= runtime.sync_peer(transition, paused) | runtime.offer_peer_completions();
            }
        }
        dirty
    }

    /// Whether a workspace transition keeps every session from starting a
    /// turn for a peer message or consumer-group work.
    fn peer_runs_paused(&self) -> bool {
        self.relocation.is_some()
            || self.sandbox.is_some()
            || self.sandbox_control.is_some()
            || !self.sandbox_holds.is_empty()
            || self.sandbox_reserving.is_some()
            || self.relocation_reserving.is_some()
            || self.sessions.iter().any(SessionRuntime::reserving)
            || self.sessions.iter().any(SessionRuntime::restoring)
            || crate::sandbox::transfer::active()
    }

    /// Shows what became of each session's consumer-group work and its `/groups` commands.
    /// The outcomes reach its automations before the tick's settle, so a run's outcomes land
    /// in the `idle` of its own busy period.
    pub(super) fn sync_peer_work(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        for runtime in &mut self.sessions {
            let Some(peer) = &mut runtime.peer else {
                continue;
            };
            let answer = poll_load(&mut peer.group_command, Some(&()));
            let (notices, reports) = peer.session.take_work();
            if !reports.is_empty() {
                peer.work_facts.restart();
                runtime.app.automation_work_reported(reports);
            }
            if let Some((_, result)) = answer {
                match result {
                    Ok(text) => runtime.peer_notice(text),
                    Err(error) => runtime.app.flash(error),
                }
                dirty = Dirty::YES;
            }
            dirty |= Dirty::from(!notices.is_empty());
            for notice in notices {
                runtime.peer_notice(notice.text);
            }
            dirty |= runtime.finish_peer_asks();
        }
        dirty
    }

    fn peer_command_ready(&mut self, index: usize) -> bool {
        if self.sessions[index]
            .app
            .refuse_disabled(Feature::AgentMessaging)
        {
            return false;
        }
        let _ = self.sync_peers();
        if self.sessions[index].peer.is_none() {
            self.sessions[index].app.flash(UNAVAILABLE.into());
            return false;
        }
        true
    }

    pub(super) fn list_peers(&mut self, index: usize) {
        self.open_peers(index, PeerView::Sessions);
    }

    fn open_peers(&mut self, index: usize, view: PeerView) {
        if !self.peer_command_ready(index) {
            return;
        }
        let runtime = &mut self.sessions[index];
        if runtime.app.awaiting_input()
            || runtime.app.lifecycle_blocker().is_some()
            || runtime.app.holds_recovery_text()
        {
            runtime.app.flash(MODAL_BLOCKED.into());
            return;
        }
        let discover = view == PeerView::Sessions;
        runtime.app.open_peer_manager(view);
        if let Some(peer) = &mut runtime.peer {
            let _ = peer.sync_manager(&mut runtime.app);
        }
        if discover {
            self.refresh_peers(index);
        }
    }

    pub(super) fn refresh_peers(&mut self, index: usize) {
        if !self.peer_command_ready(index) {
            return;
        }
        let runtime = &mut self.sessions[index];
        if !runtime.app.peer_manager.is_open() {
            return;
        }
        let generation = runtime.app.peer_manager.generation();
        if let Some(peer) = &mut runtime.peer
            && peer.discover(generation)
        {
            peer.check_setup(generation, &runtime.app);
            runtime.app.peer_manager.start_discovery();
        }
    }

    pub(super) fn review_peer_message(&mut self, index: usize, id: &str) {
        if !self.peer_command_ready(index) {
            return;
        }
        let runtime = &mut self.sessions[index];
        if !runtime.app.peer_manager.is_open() {
            return;
        }
        if let Some(peer) = &mut runtime.peer {
            match answered(peer.session.review_held(id), (), Asking::Review) {
                Ok(review) => runtime.app.peer_manager.set_review(review),
                Err(asking) => peer.asking.push(asking),
            }
        }
    }

    pub(super) fn decide_peer_message(
        &mut self,
        index: usize,
        token: PeerReviewToken,
        decision: PeerDecision,
    ) {
        if !self.peer_command_ready(index) {
            return;
        }
        let runtime = &mut self.sessions[index];
        if let Some(peer) = &mut runtime.peer {
            peer.reviewed.retain(|_, reviewed| reviewed != &token);
            match answered(
                peer.session.decide_held(&token, decision),
                (),
                Asking::Decision,
            ) {
                Ok(result) => runtime.finish_decision(result),
                Err(asking) => peer.asking.push(asking),
            }
        }
    }

    pub(super) fn set_peer_inbound(&mut self, index: usize, policy: InboundPolicy) {
        if !self.peer_command_ready(index) {
            return;
        }
        let runtime = &mut self.sessions[index];
        if let Some(peer) = &mut runtime.peer {
            match answered(
                peer.session.set_inbound(policy.clone()),
                policy.clone(),
                Asking::Inbound,
            ) {
                Ok(result) => runtime.finish_inbound(&policy, result),
                Err(asking) => peer.asking.push(asking),
            }
        }
    }

    pub(super) fn peer_messages(&mut self, index: usize, args: &str) {
        if args.trim() == HELP_ARG {
            let runtime = &mut self.sessions[index];
            if !runtime.app.refuse_disabled(Feature::AgentMessaging) {
                runtime.peer_notice(MESSAGES_HELP.into());
            }
            return;
        }
        if !self.peer_command_ready(index) {
            return;
        }
        let args: Vec<_> = args.split_whitespace().collect();
        match args.as_slice() {
            [] => self.open_peers(index, PeerView::Held),
            [action @ (APPROVE_ARG | REJECT_ARG), id] => {
                let Some(token) = self.sessions[index]
                    .peer
                    .as_mut()
                    .and_then(|peer| peer.reviewed.remove(*id))
                else {
                    self.sessions[index].app.flash(REVIEW_REQUIRED.into());
                    return;
                };
                let decision = if *action == APPROVE_ARG {
                    PeerDecision::Approve
                } else {
                    PeerDecision::Reject
                };
                self.decide_peer_message(index, token, decision);
            }
            [INBOUND_ARG, policy] => {
                let policy = match *policy {
                    AUTO_ARG => InboundPolicy::Auto,
                    ACCEPT_ARG => InboundPolicy::Accept,
                    HOLD_ARG => InboundPolicy::Hold,
                    REFUSE_ARG => InboundPolicy::Refuse,
                    _ => {
                        self.sessions[index].app.flash(MESSAGES_HELP.into());
                        return;
                    }
                };
                self.set_peer_inbound(index, policy);
            }
            _ => self.sessions[index].app.flash(MESSAGES_HELP.into()),
        }
    }

    pub(super) fn peer_topics(&mut self, index: usize, args: &str) {
        if args.trim() == HELP_ARG {
            let runtime = &mut self.sessions[index];
            if !runtime.app.refuse_disabled(Feature::AgentMessaging) {
                runtime.peer_notice(TOPICS_HELP.into());
            }
            return;
        }
        let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
        match subscription_request(&args) {
            SubscriptionRequest::Browse => {
                self.open_peers(index, PeerView::Messages);
                self.sessions[index].app.peer_manager.show_only_topics();
            }
            SubscriptionRequest::Change(change) => self.change_peer_subscriptions(index, change),
            SubscriptionRequest::Usage => {
                if self.peer_command_ready(index) {
                    self.sessions[index].app.flash(TOPICS_HELP.to_owned());
                }
            }
        }
    }

    /// Applies `change` to the subscriptions this session holds now, then
    /// offers what the new set has missed. `/topics` and the peer manager both
    /// change subscriptions here.
    pub(super) fn change_peer_subscriptions(&mut self, index: usize, change: SubscriptionChange) {
        if !self.peer_command_ready(index) {
            return;
        }
        let runtime = &mut self.sessions[index];
        let Some(peer) = &mut runtime.peer else {
            return;
        };
        let current = peer.session.controls();
        let result = match change.apply(&current.topics, current.broadcasts) {
            Ok((topics, broadcasts)) => {
                let summary = subscriptions_summary(&topics, broadcasts);
                match answered(
                    peer.session.set_subscriptions(topics, broadcasts),
                    summary.clone(),
                    Asking::Subscriptions,
                ) {
                    Ok(result) => result.map(|()| summary),
                    Err(asking) => {
                        peer.asking.push(asking);
                        return;
                    }
                }
            }
            Err(error) => Err(error),
        };
        runtime.finish_subscriptions(result);
    }

    pub(super) fn peer_groups(&mut self, index: usize, args: &str) {
        if args.trim() == HELP_ARG {
            let runtime = &mut self.sessions[index];
            if !runtime.app.refuse_disabled(Feature::AgentMessaging) {
                runtime.peer_notice(GROUPS_HELP.into());
            }
            return;
        }
        if !self.peer_command_ready(index) {
            return;
        }
        let runtime = &mut self.sessions[index];
        let Some(peer) = &mut runtime.peer else {
            return;
        };
        if peer.group_command.is_some() {
            runtime.app.flash(GROUPS_BUSY.into());
            return;
        }
        let session = peer.session.clone();
        let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
        let action = match args.as_slice() {
            [] => None,
            [action, _] if action == RETRY_ARG => Some(WorkAction::Retry),
            [action, _] if action == PAUSE_ARG => Some(WorkAction::Pause),
            [action, _] if action == CANCEL_ARG => Some(WorkAction::Cancel),
            [action, group] if action == LEAVE_ARG => {
                match answered(session.leave_group(group), group.clone(), Asking::Leave) {
                    Ok(result) => runtime.finish_leave(group, result),
                    Err(asking) => peer.asking.push(asking),
                }
                return;
            }
            [action, group] if action == JOIN_ARG => {
                let joining = session.join_group(group.clone());
                let group = group.clone();
                peer.group_command = Some(Load::start((), async move {
                    joining.await?;
                    Ok(joined_notice(&group, &session.descriptor().inbound))
                }));
                return;
            }
            _ => {
                runtime.app.flash(GROUPS_HELP.into());
                return;
            }
        };
        let work = args.get(1).cloned().unwrap_or_default();
        peer.group_command = Some(Load::start((), async move {
            match action {
                Some(action) => session
                    .manage_work(work, action)
                    .await
                    .map(|managed| managed_line(&managed)),
                None => {
                    let groups = session.consumer_groups().await?;
                    let work = session.owned_work().await?;
                    let skipped = session.skipped_work().await?;
                    Ok(groups_overview(
                        &groups,
                        &session.groups(),
                        &work,
                        &skipped,
                        &session.descriptor().inbound,
                    ))
                }
            }
        }));
    }
}

/// What `inbound` keeps a consumer-group member from taking, if anything.
fn skip_warning(inbound: &InboundPolicy) -> Option<&'static str> {
    match inbound {
        InboundPolicy::Accept => None,
        InboundPolicy::Auto => Some(AUTO_SKIPS_WORK),
        InboundPolicy::Hold | InboundPolicy::Refuse => Some(HELD_SKIPS_WORK),
    }
}

fn skip_label(hold: &PolicyHold) -> &'static str {
    match hold {
        PolicyHold::Policy => SKIPPED_HELD,
        PolicyHold::Script => SKIPPED_SCRIPTS,
    }
}

/// Confirms joining `group`, warning when `inbound` keeps this session from
/// some of its work.
pub(super) fn joined_notice(group: &str, inbound: &InboundPolicy) -> String {
    match skip_warning(inbound) {
        Some(warning) => format!("{JOINED}{group}\n{warning}"),
        None => format!("{JOINED}{group}"),
    }
}

/// The groups of this namespace, marking the ones `members` names with the
/// queued work `inbound` skips in each, then the work this session holds.
fn groups_overview(
    groups: &[WorkGroup],
    members: &[String],
    work: &[AssignedWork],
    skipped: &[SkippedWork],
    inbound: &InboundPolicy,
) -> String {
    let mut lines = Vec::new();
    if groups.is_empty() {
        lines.push(NO_GROUPS.to_owned());
    } else {
        lines.push(MEMBERS_LEGEND.to_owned());
    }
    for group in groups {
        let mark = if members.contains(&group.name) {
            MEMBER_MARK
        } else {
            NON_MEMBER_MARK
        };
        let counts = &group.counts;
        let mut line = format!(
            "{mark}{}{SUMMARY_SEPARATOR}{}{SUMMARY_SEPARATOR}concurrency {}, {} attempts, backlog {}{SUMMARY_SEPARATOR}{} pending, {} active, {} paused, {} failed",
            group.name,
            group.patterns.join(", "),
            group.policy.concurrency,
            group.policy.max_attempts,
            group.policy.max_backlog,
            counts.pending,
            counts.active,
            counts.paused,
            counts.failed,
        );
        if group.paused {
            line.push_str(GROUP_PAUSED);
        }
        lines.push(line);
        let skips: Vec<String> = skipped
            .iter()
            .filter(|skip| skip.group == group.name)
            .map(|skip| format!("{} {}", skip.count, skip_label(&skip.hold)))
            .collect();
        if !skips.is_empty() {
            lines.push(format!("{WORK_INDENT}{SKIPS}{}", skips.join(", ")));
        }
    }
    let missing: Vec<&str> = members
        .iter()
        .filter(|member| !groups.iter().any(|group| &group.name == *member))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        lines.push(format!("{MISSING_GROUPS}{}", missing.join(", ")));
    }
    if !skipped.is_empty()
        && let Some(warning) = skip_warning(inbound)
    {
        lines.push(warning.to_owned());
    }
    if work.is_empty() {
        lines.push(NO_OWNED_WORK.to_owned());
    } else {
        lines.push(OWNED_WORK.to_owned());
        lines.extend(
            work.iter()
                .map(|item| format!("{WORK_INDENT}{}", work_line(item))),
        );
    }
    lines.join("\n")
}

fn work_line(item: &AssignedWork) -> String {
    let mut line = format!(
        "{}{SUMMARY_SEPARATOR}group {}{SUMMARY_SEPARATOR}{}{SUMMARY_SEPARATOR}attempt {} of {}",
        item.work, item.group, item.state, item.attempt, item.max_attempts
    );
    if let Some(reason) = &item.reason {
        line.push_str(SUMMARY_SEPARATOR);
        line.push_str(&literal(reason, false));
    }
    line
}

/// The item a person's action left, warning when its retry may repeat effects.
fn managed_line(managed: &ManagedWork) -> String {
    let line = work_line(&managed.item);
    if managed.repeats_claims {
        format!("{line}\n{RETRY_REPEATS}")
    } else {
        line
    }
}

#[derive(Debug, PartialEq)]
enum SubscriptionRequest {
    Browse,
    Usage,
    Change(SubscriptionChange),
}

fn subscription_request(args: &[String]) -> SubscriptionRequest {
    match args.split_first() {
        None => SubscriptionRequest::Browse,
        Some((action, patterns)) if action == SUBSCRIBE_ARG && !patterns.is_empty() => {
            SubscriptionRequest::Change(SubscriptionChange::Subscribe(patterns.to_vec()))
        }
        Some((action, patterns)) if action == UNSUBSCRIBE_ARG && !patterns.is_empty() => {
            SubscriptionRequest::Change(SubscriptionChange::Unsubscribe(patterns.to_vec()))
        }
        Some((action, [state]))
            if action == BROADCAST_ARG && (state == ON_ARG || state == OFF_ARG) =>
        {
            SubscriptionRequest::Change(SubscriptionChange::Broadcasts(state == ON_ARG))
        }
        Some(_) => SubscriptionRequest::Usage,
    }
}

pub(super) fn subscriptions_summary(topics: &[String], broadcasts: bool) -> String {
    let topics = if topics.is_empty() {
        NO_TOPICS.to_owned()
    } else {
        format!("{TOPICS_LABEL}{}", topics.join(", "))
    };
    let broadcasts = if broadcasts {
        BROADCASTS_ON
    } else {
        BROADCASTS_OFF
    };
    format!("{topics}{SUMMARY_SEPARATOR}{broadcasts}")
}

/// Where the tab of a session another process takes over goes.
#[derive(Debug, PartialEq)]
enum Departure {
    /// The last tab gives way to a fresh session.
    OnlyTab,
    Background,
    /// Focus moves to the tab at `next` first.
    Focused {
        next: usize,
    },
}

fn departure(index: usize, focused: usize, tabs: usize) -> Departure {
    if tabs == 1 {
        Departure::OnlyTab
    } else if index != focused {
        Departure::Background
    } else {
        Departure::Focused {
            next: index.checked_sub(1).unwrap_or(1),
        }
    }
}

/// The write version of `id`'s last save, none while it was never saved.
fn stored_write_version(storage: &StateDir, id: SessionId) -> Result<Option<i64>, String> {
    SessionDatabase::open_state(storage)
        .and_then(|database| database.write_version(id))
        .map_err(|error| error.to_string())
}

/// A take-over the loop works through, and what it waits on once the
/// session may go.
pub(super) struct Release {
    request: ReleaseRequest,
    stage: Stage,
}

enum Stage {
    /// Waiting for the session to settle.
    Asked,
    Saving(ReleaseSave),
    /// Saved, waiting for the fresh session that takes the only tab's place.
    Replacing(Replacing),
}

/// The last save of a session letting go: what it saved, so a change made
/// meanwhile is saved too, and its result.
struct ReleaseSave {
    saved: Arc<AppSession>,
    done: SaveAcknowledgment,
}

/// The fresh session reserved for the only tab of a session letting go,
/// what that session saved, and how long the reservation is waited for.
struct Replacing {
    saved: Arc<AppSession>,
    reservation: ResetReservation,
    until: Instant,
}

/// A fresh session, its lease taken, that takes the place of the only tab.
pub(super) struct Replacement {
    session: Box<AppSession>,
    lease: SessionLease,
}

/// The last save of a session leaving for a removal, and until when it is
/// waited for: the deadline of the removal's request.
struct VacateSave {
    save: ReleaseSave,
    until: Instant,
}

/// A session leaving `root` for its removal, for its counterpart under
/// `destination` when there is one, with the save it last started.
pub(super) struct Vacating {
    root: PathBuf,
    destination: Option<PathBuf>,
    saving: VacateSave,
    stage: VacateStage,
}

/// How far a session leaving for a removal has got.
enum VacateStage {
    /// Saving, to answer `reply` once stored, then wait on `leave`. Until `busy` answers that
    /// the runtime picked no run under the dispatch lock it held as the tab held its runs.
    Agreeing {
        reply: ControlReply<()>,
        leave: Leave,
        busy: Option<Receiver<Result<bool, ControlError>>>,
    },
    /// Agreed with its save stored, waiting on the removal's word.
    Agreed(Leave),
    /// Told to go: once anything changed since is stored, its tab moves,
    /// answering `gone` once the move is stored, or closes, answering once
    /// its lease is free.
    Going(ControlReply<Departed>),
}

/// A tab leaving `root` for its removal, which moves in place to `cwd` once `reserved`
/// holds its background tasks still.
pub(super) struct MovingOut {
    root: PathBuf,
    cwd: PathBuf,
    gone: ControlReply<Departed>,
    reserved: Receiver<Result<SessionTransition, String>>,
}

/// A session whose tab may leave `root` now for its removal, to move to
/// `destination`, else to close.
struct Departing {
    root: PathBuf,
    destination: Option<PathBuf>,
    gone: ControlReply<Departed>,
}

/// Where a take-over stands after one more step.
pub(super) enum ReleaseProgress {
    /// It waits on, once the actions a cancelled turn leaves are dispatched.
    Pending(Release, Vec<Action>),
    /// The session is saved and settled: close it now, the only tab giving
    /// way to the replacement, then answer.
    Close(ReleaseRequest, Option<Replacement>),
    /// It ended with the session open here: refused, or given up on.
    Ended,
}

impl Release {
    pub(super) fn new(request: ReleaseRequest) -> Self {
        Self {
            request,
            stage: Stage::Asked,
        }
    }

    pub(super) fn session(&self) -> SessionId {
        self.request.session()
    }

    pub(super) fn refuse(self, reason: String) {
        self.request.refuse(reason);
    }
}

impl SessionRuntime {
    /// Moves the session one step toward letting go of it for `release`.
    /// What holds it here, `transition` naming the change under way in this
    /// terminal, makes a take-over once the turn ends wait and refuses one
    /// now. Once the session may go it is saved without blocking, and closes
    /// only if, the save stored, the asker still waits. The `only_tab`
    /// waits for a fresh session to take its place, reserved without
    /// blocking too. All of it waits at most until the deadline the asker
    /// set.
    pub(super) fn advance_release(
        &mut self,
        release: Release,
        transition: Option<&'static str>,
        only_tab: bool,
    ) -> ReleaseProgress {
        self.advance_release_at(release, transition, only_tab, SystemTime::now())
    }

    /// [`Self::advance_release`] with the clock reading `now`.
    fn advance_release_at(
        &mut self,
        mut release: Release,
        transition: Option<&'static str>,
        only_tab: bool,
        now: SystemTime,
    ) -> ReleaseProgress {
        if self.lease.is_private() {
            release.refuse(UNKNOWN_SESSION.into());
            return ReleaseProgress::Ended;
        }
        match mem::replace(&mut release.stage, Stage::Asked) {
            Stage::Saving(saving) => {
                return self.finish_release_save(
                    release.request,
                    saving,
                    transition,
                    only_tab,
                    now,
                );
            }
            Stage::Replacing(replacing) => {
                return self.finish_replacement(release.request, replacing, transition, now);
            }
            Stage::Asked => {}
        }
        if release.request.abandoned_at(now) {
            return self.given_up(release.request);
        }
        if let Some(blocker) = self.release_blocker(transition) {
            return self.held_back(release, blocker);
        }
        match release.request.step(self.quiescent()) {
            ReleaseStep::Close => match self.app.lifecycle_blocker() {
                Some(blocker) => self.held_back(release, blocker),
                None => {
                    release.stage = Stage::Saving(self.save_for_release());
                    ReleaseProgress::Pending(release, Vec::new())
                }
            },
            ReleaseStep::Cancel => ReleaseProgress::Pending(release, self.app.handle_cancel()),
            ReleaseStep::Wait => ReleaseProgress::Pending(release, Vec::new()),
        }
    }

    /// What keeps the session here whatever its turn does: unsaved
    /// workbench edits, a change under way in this terminal, or work of its
    /// own it must finish.
    fn release_blocker(&self, transition: Option<&'static str>) -> Option<Cow<'static, str>> {
        if self.app.workbench_blocks_workspace_change() {
            return Some(Cow::Borrowed(RELEASE_UNSAVED_EDITS));
        }
        transition
            .map(Cow::Borrowed)
            .or_else(|| self.app.standing_blocker())
    }

    /// A take-over once the turn ends waits while `blocker` holds; one now
    /// is refused with it.
    fn held_back(&mut self, release: Release, blocker: Cow<'static, str>) -> ReleaseProgress {
        if release.request.when() == ReleaseWhen::Idle {
            return ReleaseProgress::Pending(release, Vec::new());
        }
        self.peer_notice(format!("{RELEASE_KEPT} {blocker}"));
        release.refuse(blocker.into_owned());
        ReleaseProgress::Ended
    }

    /// Starts saving what the session holds now, for the process taking it
    /// over. Peer messages stop reaching it meanwhile.
    fn save_for_release(&mut self) -> ReleaseSave {
        self.close_peer();
        self.app.checkpoint_now();
        ReleaseSave {
            saved: Arc::clone(&self.app.state.session),
            done: self.app.save_answered(),
        }
    }

    /// The asker of `request` stopped waiting, so the session stays here.
    /// It is answered that the terminal did not let go in time, as its own
    /// wait ending would say, should it still be listening.
    fn given_up(&mut self, request: ReleaseRequest) -> ReleaseProgress {
        self.peer_notice(RELEASE_ABANDONED.into());
        request.refuse(RELEASE_TIMED_OUT.into());
        ReleaseProgress::Ended
    }

    /// Closes the session once its save is stored, as [`Self::may_close`]
    /// says, waiting for the save as long as the asker waits.
    fn finish_release_save(
        &mut self,
        request: ReleaseRequest,
        saving: ReleaseSave,
        transition: Option<&'static str>,
        only_tab: bool,
        now: SystemTime,
    ) -> ReleaseProgress {
        let stored = match saving.done.try_recv() {
            Err(TryRecvError::Empty) if !request.abandoned_at(now) => {
                return ReleaseProgress::Pending(
                    Release {
                        request,
                        stage: Stage::Saving(saving),
                    },
                    Vec::new(),
                );
            }
            Err(TryRecvError::Empty) => {
                self.install_peer();
                return self.given_up(request);
            }
            Err(TryRecvError::Disconnected) => Err(RELEASE_WRITER_GONE.to_owned()),
            Ok(stored) => stored.map_err(|error| error.to_string()),
        };
        let request = match self.may_close(request, &saving.saved, stored, transition, now) {
            ReleaseProgress::Close(request, _) => request,
            stays => return stays,
        };
        if !only_tab {
            return ReleaseProgress::Close(request, None);
        }
        match self.app.reserve_reset(RELEASE_RESET_LIMIT) {
            Ok(reservation) => ReleaseProgress::Pending(
                Release {
                    request,
                    stage: Stage::Replacing(Replacing {
                        saved: saving.saved,
                        reservation,
                        until: Instant::now() + RELEASE_RESET_LIMIT,
                    }),
                },
                Vec::new(),
            ),
            Err(error) => {
                self.install_peer();
                self.app.flash(error.clone());
                request.refuse(error);
                ReleaseProgress::Ended
            }
        }
    }

    /// Closes the session once the fresh session for its only tab is
    /// reserved, as [`Self::may_close`] says. Whenever the tab stays, the
    /// reservation is let go of off the loop.
    fn finish_replacement(
        &mut self,
        request: ReleaseRequest,
        replacing: Replacing,
        transition: Option<&'static str>,
        now: SystemTime,
    ) -> ReleaseProgress {
        let reserved = match replacing.reservation.lease.try_take() {
            Err(TryRecvError::Empty)
                if Instant::now() < replacing.until && !request.abandoned_at(now) =>
            {
                return ReleaseProgress::Pending(
                    Release {
                        request,
                        stage: Stage::Replacing(replacing),
                    },
                    Vec::new(),
                );
            }
            Err(TryRecvError::Empty) => Err(RELEASE_RESET_TIMED_OUT.to_owned()),
            Err(TryRecvError::Disconnected) => Err(RELEASE_RESET_GONE.to_owned()),
            Ok(reserved) => reserved,
        };
        let waited = reserved.as_ref().map(|_| ()).map_err(String::clone);
        match self.may_close(request, &replacing.saved, waited, transition, now) {
            ReleaseProgress::Close(request, _) => ReleaseProgress::Close(
                request,
                reserved.ok().map(|lease| Replacement {
                    session: replacing.reservation.session,
                    lease,
                }),
            ),
            stays => {
                if let Ok(lease) = reserved {
                    let_go_off_loop(lease);
                }
                stays
            }
        }
    }

    /// Whether the session, saved as `saved`, may close now that what it
    /// waited on came as `waited`: [`ReleaseProgress::Close`] with no
    /// replacement if so, else where the take-over goes, the session
    /// staying here. It stays when the asker
    /// gave up, the wait failed, something came to keep it here, as
    /// before the save, or it changed, the draft included, which saves it
    /// again.
    fn may_close(
        &mut self,
        request: ReleaseRequest,
        saved: &Arc<AppSession>,
        waited: Result<(), String>,
        transition: Option<&'static str>,
        now: SystemTime,
    ) -> ReleaseProgress {
        let stays = if request.abandoned_at(now) {
            self.given_up(request)
        } else if let Err(error) = waited {
            self.app.flash(error.clone());
            request.refuse(error);
            ReleaseProgress::Ended
        } else if let Some(blocker) = self
            .release_blocker(transition)
            .or_else(|| self.app.lifecycle_blocker())
        {
            self.held_back(Release::new(request), blocker)
        } else {
            self.app.checkpoint_now();
            if Arc::ptr_eq(saved, &self.app.state.session) && self.quiescent() {
                return ReleaseProgress::Close(request, None);
            }
            ReleaseProgress::Pending(Release::new(request), Vec::new())
        };
        self.install_peer();
        stays
    }

    pub(super) fn release_label(&self) -> String {
        let session = &self.app.state.session;
        if session.title.is_empty() {
            session.id.to_string()
        } else {
            session.title.clone()
        }
    }

    /// Puts the fresh session reserved for the only tab in place of the one
    /// taken over, as an idle `/new` does, with what ends once the session
    /// taken over is free to lease.
    fn give_way(
        &mut self,
        Replacement { session, lease }: Replacement,
        ctx: &SpawnCtx,
    ) -> Result<(Vec<Action>, Task<()>), String> {
        let free = once_free(&self.lease);
        let actions = self.replace_session(
            ctx,
            |app| Ok(app.prepare_reserved_reset(*session, lease)),
            App::commit_session_reset,
        )?;
        Ok((actions, free))
    }

    /// Stops the agent of a tab closing for the process taking its session
    /// over, letting go of the session's lease off the loop, since the agent
    /// may have ended and let go of its share already. What comes back ends
    /// once the agent has stopped and the session is free to lease.
    fn retire(self) -> Task<()> {
        let SessionRuntime { handles, lease, .. } = self;
        let stopped = handles.release();
        smol::spawn(async move {
            smol::unblock(move || drop(lease)).await;
            stopped.await;
        })
    }

    /// Agrees to leave `root` for its removal: refused while the session is
    /// busy by the rules a directory change follows, or leaves already.
    /// Otherwise no run starts here from now on, and what the session holds
    /// is saved, the removal hearing once [`Self::settled_vacate`] finds it
    /// stored, then told by `leave` whether the tab leaves for its
    /// counterpart under `destination`. A save not stored by `deadline`
    /// refuses.
    pub(super) fn vacate(
        &mut self,
        root: PathBuf,
        destination: Option<PathBuf>,
        deadline: Instant,
        leave: Leave,
        reply: ControlReply<()>,
    ) {
        if self.vacating.is_some() {
            return reply.send(Err(ControlError::BeingRemoved));
        }
        let pending_revert = self.app.state.session.meta.pending_revert.is_some();
        if cwd_change_blocker([(self.quiescent(), pending_revert)]).is_some() {
            return reply.send(Err(self.busy()));
        }
        self.hold_for_vacate(root, destination, deadline, leave, reply);
    }

    /// Holds the runs the session starts on its own account and saves it for [`Self::vacate`],
    /// once the tab found it idle. A run the session picked since still runs, so the removal
    /// is refused as busy, at once or, when the runtime held its dispatch lock, once it lets go.
    fn hold_for_vacate(
        &mut self,
        root: PathBuf,
        destination: Option<PathBuf>,
        deadline: Instant,
        leave: Leave,
        reply: ControlReply<()>,
    ) {
        let busy = self.handles.begin_vacate(&root);
        let busy = match busy.try_recv() {
            Ok(Ok(false)) => None,
            Err(TryRecvError::Empty) => Some(busy),
            Ok(Err(refused)) => {
                self.handles.end_vacate();
                return reply.send(Err(refused));
            }
            Ok(Ok(true)) | Err(TryRecvError::Disconnected) => {
                self.handles.end_vacate();
                return reply.send(Err(self.busy()));
            }
        };
        self.app.being_removed = true;
        let saving = self.save_for_vacate(deadline);
        self.vacating = Some(Vacating {
            root,
            destination,
            saving,
            stage: VacateStage::Agreeing { reply, leave, busy },
        });
    }

    fn busy(&self) -> ControlError {
        ControlError::Busy {
            session_id: self.id(),
        }
    }

    /// Moves the leaving of this session one step: its save stored, it
    /// agrees, then heeds the removal's word, and once told to go, departs.
    /// Whenever its save is stored but the session changed since, it saves
    /// again first. It stays when a save failed or, being `alone` with
    /// nowhere to move, no other tab would stay open, answering why. It
    /// stays as busy when its runtime picked a run under the dispatch lock
    /// it held as the tab held its runs, or held the lock past the deadline.
    fn settled_vacate(&mut self, alone: bool, now: Instant) -> Option<Departing> {
        let Vacating {
            root,
            destination,
            saving,
            stage,
        } = self.vacating.take()?;
        let stage = match stage {
            VacateStage::Agreed(leave) => match leave.verdict() {
                Verdict::Undecided => {
                    self.vacating = Some(Vacating {
                        root,
                        destination,
                        saving,
                        stage: VacateStage::Agreed(leave),
                    });
                    return None;
                }
                Verdict::Stay => {
                    self.stay();
                    return None;
                }
                Verdict::Go(gone) => {
                    let vacating = Vacating {
                        root,
                        destination,
                        saving,
                        stage: VacateStage::Going(gone),
                    };
                    return self.depart_once_saved(vacating, alone);
                }
            },
            VacateStage::Agreeing {
                reply,
                leave,
                busy: Some(busy),
            } => match busy.try_recv() {
                Ok(Ok(false)) => VacateStage::Agreeing {
                    reply,
                    leave,
                    busy: None,
                },
                Err(TryRecvError::Empty) if now < saving.until => {
                    self.vacating = Some(Vacating {
                        root,
                        destination,
                        saving,
                        stage: VacateStage::Agreeing {
                            reply,
                            leave,
                            busy: Some(busy),
                        },
                    });
                    return None;
                }
                Ok(Err(refused)) => {
                    self.stay();
                    reply.send(Err(refused));
                    return None;
                }
                Ok(Ok(true)) | Err(_) => {
                    self.stay();
                    reply.send(Err(self.busy()));
                    return None;
                }
            },
            stage => stage,
        };
        let stored = match saving.save.done.try_recv() {
            Err(TryRecvError::Empty) if now < saving.until => {
                self.vacating = Some(Vacating {
                    root,
                    destination,
                    saving,
                    stage,
                });
                return None;
            }
            Err(TryRecvError::Empty) => Err(VACATE_SAVE_TIMED_OUT.to_owned()),
            Err(TryRecvError::Disconnected) => Err(RELEASE_WRITER_GONE.to_owned()),
            Ok(stored) => stored.map_err(|error| error.to_string()),
        };
        let vacating = Vacating {
            root,
            destination,
            saving,
            stage,
        };
        match stored {
            Ok(()) => self.depart_once_saved(vacating, alone),
            Err(error) => {
                self.refuse_vacate(vacating.stage, error);
                None
            }
        }
    }

    /// With the save of `vacating` stored: saves again should the session
    /// have changed since, else agrees, or departs once told to go.
    fn depart_once_saved(
        &mut self,
        Vacating {
            root,
            destination,
            saving,
            stage,
        }: Vacating,
        alone: bool,
    ) -> Option<Departing> {
        if alone && self.moving_to(&root, destination.as_deref()).is_none() {
            self.refuse_vacate(stage, VACATE_ONLY_TAB.to_owned());
            return None;
        }
        self.app.checkpoint_now();
        let (saving, stage) = if Arc::ptr_eq(&saving.save.saved, &self.app.state.session) {
            match stage {
                VacateStage::Going(gone) => {
                    return Some(Departing {
                        root,
                        destination,
                        gone,
                    });
                }
                VacateStage::Agreeing { reply, leave, .. } => {
                    reply.send(Ok(()));
                    (saving, VacateStage::Agreed(leave))
                }
                agreed @ VacateStage::Agreed(_) => (saving, agreed),
            }
        } else {
            (self.save_for_vacate(saving.until), stage)
        };
        self.vacating = Some(Vacating {
            root,
            destination,
            saving,
            stage,
        });
        None
    }

    /// Stays after all, `refusal` saying why to the removal and here.
    fn refuse_vacate(&mut self, stage: VacateStage, refusal: String) {
        self.stay();
        self.app.flash(refusal.clone());
        let refused = ControlError::Failed(refusal);
        match stage {
            VacateStage::Agreeing { reply, .. } => reply.send(Err(refused)),
            VacateStage::Going(gone) => gone.send(Err(refused)),
            VacateStage::Agreed(_) => {}
        }
    }

    /// Where this tab moves when it leaves `root`: its counterpart under
    /// `destination`, the main checkout, while that is a directory and the
    /// tab works locally.
    fn moving_to(&self, root: &Path, destination: Option<&Path>) -> Option<PathBuf> {
        let destination = destination.filter(|destination| destination.is_dir())?;
        self.app
            .workspace_session
            .is_none()
            .then(|| counterpart(Path::new(&self.app.state.session.cwd), root, destination))
    }

    /// Waits until the tab moving out is held still, which the next pass of [`vacate_tabs`]
    /// takes up.
    #[cfg(test)]
    pub(super) fn wait_held(&mut self, within: Duration) {
        if let Some(moving) = &mut self.moving_out {
            let (answer, held) = flume::bounded(1);
            if let Ok(reserved) = moving.reserved.recv_timeout(within) {
                let _ = answer.send(reserved);
            }
            moving.reserved = held;
        }
    }

    /// [`Self::move_out_reserved`], holding the tab still first.
    #[cfg(test)]
    fn move_out(
        &mut self,
        cwd: PathBuf,
        ctx: &SpawnCtx,
    ) -> Result<SaveAcknowledgment, ControlError> {
        let reserved = self
            .reserve_own_rebind()?
            .recv()
            .unwrap_or_else(|_| Err(RESERVATION_ABANDONED.into()));
        self.move_out_reserved(cwd, reserved, ctx)
    }

    /// Moves this tab in place to `cwd` once `reserved` holds it still and it may still move,
    /// its process and other tabs staying where they are, takes prompts again, and saves
    /// where it moved to.
    fn move_out_reserved(
        &mut self,
        cwd: PathBuf,
        reserved: Result<SessionTransition, String>,
        ctx: &SpawnCtx,
    ) -> Result<SaveAcknowledgment, ControlError> {
        let reserved = reserved.map_err(ControlError::Failed)?;
        self.refuse_busy_rebind()?;
        let permissions = ctx.permissions_in(&cwd);
        self.apply_prepared_workspace_rebind(
            WorkspaceRebindTarget::Local {
                cwd: cwd.clone(),
                permissions,
            },
            &reserved,
            ctx,
        )?;
        self.stay();
        self.app.main_chat().push(DisplayMessage::new(
            DisplayRole::Notice,
            format!("{MOVED_OUT} {}", cwd.display()),
        ));
        Ok(self.app.save_answered())
    }

    /// Starts saving what the session holds now, for the removal it
    /// leaves for, which waits for it until `until`.
    fn save_for_vacate(&mut self, until: Instant) -> VacateSave {
        VacateSave {
            save: self.save_for_release(),
            until,
        }
    }

    /// Takes prompts again, the removal it agreed to leave for not going
    /// ahead.
    fn stay(&mut self) {
        self.app.being_removed = false;
        self.handles.end_vacate();
        self.install_peer();
    }
}

impl EventLoop<'_> {
    /// Takes in a take-over another process of this user asks for. The
    /// session hears of it at once, and lets go once [`Self::advance_releases`]
    /// finds it may.
    pub(super) fn hear_release(&mut self, request: ReleaseRequest) {
        let Some(index) = self.position(request.session()) else {
            request.refuse(UNKNOWN_SESSION.into());
            return;
        };
        if !self.sessions[index].app.runtime_in_process {
            self.sessions[index].peer_notice(format!("{RELEASE_KEPT} {RELEASE_JOINED}"));
            request.refuse(RELEASE_JOINED.into());
            return;
        }
        let notice = match request.when() {
            ReleaseWhen::Idle => RELEASE_WAITS,
            ReleaseWhen::Now => RELEASE_NOW,
        };
        self.sessions[index].peer_notice(notice.into());
        self.releases.push(Release::new(request));
    }

    /// Moves every take-over one step, as [`SessionRuntime::advance_release`]
    /// says, and closes the sessions that may go now.
    pub(super) fn advance_releases(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        let transition = self.peer_runs_paused().then_some(RELEASE_TRANSITION);
        for release in mem::take(&mut self.releases) {
            let Some(index) = self.position(release.session()) else {
                release.refuse(UNKNOWN_SESSION.into());
                continue;
            };
            if self.sessions[index].stepping() {
                self.releases.push(release);
                continue;
            }
            let only_tab = self.sessions.len() == 1;
            match self.sessions[index].advance_release(release, transition, only_tab) {
                ReleaseProgress::Pending(release, actions) => {
                    dirty |= Dirty::from(!actions.is_empty());
                    self.dispatch(index, actions);
                    self.releases.push(release);
                }
                ReleaseProgress::Close(request, replacement) => {
                    dirty = Dirty::YES;
                    match self.let_go(index, replacement) {
                        Ok(free) => answer_once_stored(request, free, &self.ctx),
                        Err(error) => {
                            self.sessions[index].install_peer();
                            self.sessions[index].app.flash(error.clone());
                            request.refuse(error);
                        }
                    }
                }
                ReleaseProgress::Ended => dirty = Dirty::YES,
            }
        }
        dirty
    }

    /// Closes the tab at `index`, whose session is saved, for the process
    /// taking it over, the only tab giving way to `replacement`, and says
    /// so in the tab left in front. What comes back ends once the session
    /// is free to lease. An error leaves the tab open.
    fn let_go(
        &mut self,
        index: usize,
        replacement: Option<Replacement>,
    ) -> Result<Task<()>, String> {
        let label = self.sessions[index].release_label();
        let free = match (
            departure(index, self.focused, self.sessions.len()),
            replacement,
        ) {
            (Departure::OnlyTab, Some(replacement)) => {
                let (actions, free) = self.sessions[index].give_way(replacement, &self.ctx)?;
                self.dispatch(index, actions);
                free
            }
            (Departure::OnlyTab, None) => return Err(RELEASE_UNREPLACED.into()),
            (departure, replacement) => {
                if let Some(Replacement { lease, .. }) = replacement {
                    let_go_off_loop(lease);
                }
                if let Departure::Focused { next } = departure {
                    self.focused = next;
                }
                self.remove_runtime(index).retire()
            }
        };
        self.focused_app().main_chat().push(DisplayMessage::new(
            DisplayRole::Notice,
            format!("{TAKEN_OVER} “{label}”"),
        ));
        Ok(free)
    }

    /// Takes in a removal's request that a tab's runtime handed back, as the tab takes one it
    /// hears itself. A tab gone since answers as a closed one.
    pub(super) fn hear_vacate(
        &mut self,
        VacateAsk {
            session,
            request:
                VacateRequest {
                    root,
                    destination,
                    deadline,
                    leave,
                    reply,
                },
        }: VacateAsk,
    ) {
        let Some(index) = self.position(session) else {
            return reply.send(Err(ControlError::Closed));
        };
        let vacate = SessionCommand::Vacate {
            root,
            destination,
            deadline,
            leave,
            reply,
        };
        self.start_own(index, vacate);
    }

    /// Moves each session leaving a worktree being removed one step, as
    /// [`vacate_tabs`] says.
    pub(super) fn advance_vacates(&mut self) -> Dirty {
        vacate_tabs(&mut self.sessions, &mut self.focused, &self.ctx)
    }

    /// Waits for the save every release and every removal departure started, and for each
    /// departure's [`Vacating::checked`], keeping each result for its machine to read. Answers
    /// whether each came within `within`.
    #[cfg(test)]
    pub(super) fn departure_saves_landed(&mut self, within: Duration) -> bool {
        self.releases
            .iter_mut()
            .filter_map(|release| match &mut release.stage {
                Stage::Saving(save) => Some(save),
                _ => None,
            })
            .all(|save| save.landed(within))
            && self
                .sessions
                .iter_mut()
                .filter_map(|runtime| runtime.vacating.as_mut())
                .all(|vacating| vacating.landed(within))
    }
}

#[cfg(test)]
impl Vacating {
    /// Waits until the runtime answered whether it picked a run under the dispatch lock it held
    /// as the tab held its runs, and the save last started is stored, keeping both for the
    /// machine to read. Answers whether both came within `within`.
    fn landed(&mut self, within: Duration) -> bool {
        self.checked(within) && self.saving.save.landed(within)
    }

    /// Waits until the runtime answered whether it picked a run under the dispatch lock it held
    /// as the tab held its runs, keeping the answer for the machine to read.
    fn checked(&mut self, within: Duration) -> bool {
        let VacateStage::Agreeing {
            busy: Some(busy), ..
        } = &mut self.stage
        else {
            return true;
        };
        let answer = match busy.recv_timeout(within) {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => return false,
        };
        let (kept, keeping) = flume::bounded(1);
        let _ = kept.send(answer);
        *busy = keeping;
        true
    }
}

#[cfg(test)]
impl ReleaseSave {
    /// Waits until this save is stored, keeping its result for the machine to read. Answers
    /// whether it was stored within `within`, or was already read.
    fn landed(&mut self, within: Duration) -> bool {
        let result = match self.done.recv_timeout(within) {
            Ok(result) => result,
            Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => return false,
        };
        let stored = result.is_ok();
        let (done, kept) = flume::bounded(1);
        let _ = done.send(result);
        self.done = kept.into();
        stored
    }
}

/// Moves each of `sessions` leaving a worktree being removed one step, as
/// [`SessionRuntime::settled_vacate`] says, judging a tab `alone` when no
/// other tab stays. A tab told to go moves in place to its counterpart in
/// the main checkout, answering the removal once the move is stored, and
/// closes when it cannot, answering once its lease is free. The only tab
/// stays instead of closing, refusing the removal.
pub(super) fn vacate_tabs(
    sessions: &mut Vec<SessionRuntime>,
    focused: &mut usize,
    ctx: &SpawnCtx,
) -> Dirty {
    let mut dirty = Dirty::NO;
    for index in (0..sessions.len()).rev() {
        if sessions[index].stepping() {
            continue;
        }
        let (root, gone, moved) = if let Some(moving) = sessions[index].moving_out.take() {
            let reserved = match moving.reserved.try_recv() {
                Err(TryRecvError::Empty) => {
                    sessions[index].moving_out = Some(moving);
                    continue;
                }
                Err(TryRecvError::Disconnected) => Err(RESERVATION_ABANDONED.to_owned()),
                Ok(reserved) => reserved,
            };
            dirty = Dirty::YES;
            let MovingOut {
                root, cwd, gone, ..
            } = moving;
            let moved = sessions[index].move_out_reserved(cwd.clone(), reserved, ctx);
            (root, gone, Some((cwd, moved)))
        } else {
            if sessions[index].vacating.is_none() {
                continue;
            }
            let alone = !sessions
                .iter()
                .enumerate()
                .any(|(other, runtime)| other != index && runtime.vacating.is_none());
            let departing = sessions[index].settled_vacate(alone, Instant::now());
            dirty |= Dirty::from(sessions[index].vacating.is_none());
            let Some(Departing {
                root,
                destination,
                gone,
            }) = departing
            else {
                continue;
            };
            match sessions[index].moving_to(&root, destination.as_deref()) {
                Some(cwd) => match sessions[index].reserve_own_rebind() {
                    Ok(reserved) => {
                        sessions[index].moving_out = Some(MovingOut {
                            root,
                            cwd,
                            gone,
                            reserved,
                        });
                        continue;
                    }
                    Err(error) => (root, gone, Some((cwd, Err(error)))),
                },
                None => (root, gone, None),
            }
        };
        if let Some((cwd, moved)) = moved {
            match moved {
                Ok(saved) => {
                    answer_moved_once_stored(sessions[index].id(), cwd, saved, gone);
                    continue;
                }
                Err(error) if sessions.len() == 1 => {
                    let stage = VacateStage::Going(gone);
                    sessions[index].refuse_vacate(stage, error.to_string());
                    continue;
                }
                Err(error) => warn!(
                    %error,
                    session = %sessions[index].id(),
                    worktree = %root.display(),
                    destination = %cwd.display(),
                    "a tab leaving a worktree being removed could not move, so it closes"
                ),
            }
        }
        let label = sessions[index].release_label();
        if let Departure::Focused { next } = departure(index, *focused, sessions.len()) {
            *focused = next;
        }
        sessions[index].vacate_link(&root);
        let runtime = remove_tab(sessions, focused, index);
        let released = runtime.lease.released();
        runtime.retire().detach();
        sessions[*focused].app.main_chat().push(DisplayMessage::new(
            DisplayRole::Notice,
            format!("{VACATED} “{label}”"),
        ));
        smol::spawn(async move {
            let _ = released.recv_async().await;
            gone.send(Ok(Departed::Closed));
        })
        .detach();
    }
    dirty
}

/// Tells the removal the tab of `session` moved to `cwd` once `saved`
/// says the move is stored, or why it is not. The wait runs off the loop.
fn answer_moved_once_stored(
    session: SessionId,
    cwd: PathBuf,
    saved: SaveAcknowledgment,
    gone: ControlReply<Departed>,
) {
    smol::spawn(async move {
        let stored = saved
            .recv_async()
            .await
            .map_err(|_| RELEASE_WRITER_GONE.to_owned())
            .and_then(|stored| stored.map_err(|error| error.to_string()));
        match stored {
            Ok(()) => gone.send(Ok(Departed::Moved(cwd))),
            Err(error) => {
                warn!(%error, %session, "the move of a tab out of a worktree being removed was not stored");
                gone.send(Err(ControlError::Failed(error)));
            }
        }
    })
    .detach();
}

/// What ends once every share of `lease` is gone and the session is free to lease.
fn once_free(lease: &SessionLease) -> Task<()> {
    let released = lease.released();
    smol::spawn(async move {
        let _ = released.recv_async().await;
    })
}

/// Tells the process taking a session over that it may, with the write
/// version of its last save, once `free` ended and the writer stored
/// everything queued before then, the saves the session gave way and
/// stopped with included. The wait runs off the loop.
fn answer_once_stored(request: ReleaseRequest, free: Task<()>, ctx: &SpawnCtx) {
    let writer = Arc::clone(&ctx.storage_writer);
    let storage = ctx.storage.clone();
    smol::spawn(async move {
        free.await;
        let flushed = writer.flushed();
        smol::unblock(move || {
            let id = request.session();
            let stored = flushed
                .recv()
                .map_err(|_| RELEASE_WRITER_GONE.to_owned())
                .and_then(|stored| stored.map_err(|error| error.to_string()));
            if let Err(error) = stored {
                warn!(%error, session = %id, "last save of a session let go not stored");
                request.refuse(error);
                return;
            }
            request.released(stored_write_version(&storage, id).unwrap_or_else(|error| {
                warn!(%error, session = %id, "write version of a session let go unread");
                None
            }));
        })
        .await;
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use caudra_config::{InboundPolicy, sandbox::SandboxName};
    use flume::Sender;
    use test_case::test_case;

    use caudra_agent::peers::{AssignedWork, ManagedWork, PolicyHold, SkippedWork, WorkGroup};
    use caudra_storage::messages::{GroupPolicy, WorkCounts};

    use super::{
        AUTO_SKIPS_WORK, BROADCASTS_OFF, BROADCASTS_ON, Departure, GROUP_PAUSED, HELD_SKIPS_WORK,
        JOINED, LOAD_STOPPED, Load, MEMBER_MARK, MEMBERS_LEGEND, MISSING_GROUPS, NO_GROUPS,
        NO_OWNED_WORK, NO_TOPICS, NON_MEMBER_MARK, OWNED_WORK, RETRY_REPEATS, SKIPPED_HELD,
        SKIPPED_SCRIPTS, SKIPS, SubscriptionRequest, TOPICS_LABEL, WORK_INDENT, departure,
        ensure_load, groups_overview, joined_notice, lists_status, managed_line, peer_blocked,
        peer_status, poll_due, poll_load, subscription_request, subscriptions_summary,
    };
    use caudra_agent::types::{TodoItem, TodoPriority, TodoStatus, ToolOutput};
    use caudra_terminal_host::status::PaneState;

    use crate::AppSession;
    use crate::app::App;
    use crate::app::tests::{remote_binding, test_app};
    use crate::chat::tests::{subagent_chat, tool_done};
    use crate::components::peer_manager::{HISTORY_POLL, SubscriptionChange};
    use crate::components::{ExitRequest, Status};

    const ERROR: &str = "The model request failed";
    const MODEL: &str = "test";
    const CWD: &str = ".";
    const SANDBOX: &str = "test";
    const GENERATION: u64 = 7;
    const SUBSCRIBED: &str = "ci.*";
    const ADDED: &str = "deploy.**";
    const GROUP: &str = "builds";
    const OTHER_GROUP: &str = "docs";
    const GONE_GROUP: &str = "retired";
    const WORK: &str = "bright-calm-river";
    const PAUSED: &str = "paused";
    const TOPIC: &str = "ci.failures";
    const PUBLISHER: &str = "nightly";
    const HOSTILE_REASON: &str = "Retry later\x1b[2J";
    const ESCAPE: char = '\x1b';
    const TODO_TOOL: &str = "todo_write";
    const MAIN_TODO_CALL: &str = "main-todos";
    const SUBAGENT_TODO_CALL: &str = "subagent-todos";
    const MAIN_TODO: &str = "Ship the parser";
    const SUBAGENT_TODO: &str = "Read the grammar";

    type Answer = Result<(), String>;

    fn words(values: &[&str]) -> Vec<String> {
        values.iter().copied().map(str::to_owned).collect()
    }

    fn group(name: &str, paused: bool) -> WorkGroup {
        WorkGroup {
            name: name.into(),
            patterns: words(&[SUBSCRIBED]),
            policy: GroupPolicy::default(),
            paused,
            created_ms: 0,
            counts: WorkCounts::default(),
        }
    }

    fn held_work() -> AssignedWork {
        AssignedWork {
            work: WORK.into(),
            group: GROUP.into(),
            state: PAUSED.into(),
            attempt: 1,
            max_attempts: GroupPolicy::default().max_attempts,
            topic: Some(TOPIC.into()),
            publisher: PUBLISHER.into(),
            reason: Some(HOSTILE_REASON.into()),
            result: None,
        }
    }

    fn skipped(hold: PolicyHold, count: u64) -> SkippedWork {
        SkippedWork {
            group: GROUP.into(),
            hold,
            count,
        }
    }

    #[test]
    fn groups_overview_marks_memberships_skipped_work_and_held_work() {
        let overview = groups_overview(
            &[group(GROUP, false), group(OTHER_GROUP, true)],
            &words(&[GROUP, GONE_GROUP]),
            &[held_work()],
            &[
                skipped(PolicyHold::Policy, 1),
                skipped(PolicyHold::Script, 2),
            ],
            &InboundPolicy::Auto,
        );
        let lines: Vec<&str> = overview.lines().collect();
        assert_eq!(lines[0], MEMBERS_LEGEND);
        assert!(lines[1].starts_with(&format!("{MEMBER_MARK}{GROUP}")));
        assert!(!lines[1].ends_with(GROUP_PAUSED));
        assert_eq!(
            lines[2],
            format!("{WORK_INDENT}{SKIPS}1 {SKIPPED_HELD}, 2 {SKIPPED_SCRIPTS}")
        );
        assert!(lines[3].starts_with(&format!("{NON_MEMBER_MARK}{OTHER_GROUP}")));
        assert!(lines[3].ends_with(GROUP_PAUSED));
        assert_eq!(lines[4], format!("{MISSING_GROUPS}{GONE_GROUP}"));
        assert_eq!(lines[5], AUTO_SKIPS_WORK);
        assert_eq!(lines[6], OWNED_WORK);
        assert!(lines[7].starts_with(&format!("{WORK_INDENT}{WORK}")));
        assert!(!overview.contains(ESCAPE));
    }

    #[test_case(InboundPolicy::Accept, None; "accept")]
    #[test_case(InboundPolicy::Auto, Some(AUTO_SKIPS_WORK); "auto")]
    #[test_case(InboundPolicy::Hold, Some(HELD_SKIPS_WORK); "hold")]
    #[test_case(InboundPolicy::Refuse, Some(HELD_SKIPS_WORK); "refuse")]
    fn joining_warns_when_the_inbound_policy_skips_work(
        inbound: InboundPolicy,
        warning: Option<&str>,
    ) {
        let notice = joined_notice(GROUP, &inbound);
        let lines: Vec<&str> = notice.lines().collect();
        assert_eq!(lines[0], format!("{JOINED}{GROUP}"));
        assert_eq!(lines.get(1).copied(), warning);
    }

    #[test_case(false; "never_claimed")]
    #[test_case(true; "claimed_before")]
    fn retried_work_warns_only_when_earlier_claims_may_repeat(repeats_claims: bool) {
        let line = managed_line(&ManagedWork {
            item: held_work(),
            repeats_claims,
        });
        let lines: Vec<&str> = line.lines().collect();
        assert!(lines[0].starts_with(WORK));
        assert_eq!(
            lines.get(1).copied(),
            repeats_claims.then_some(RETRY_REPEATS)
        );
    }

    #[test]
    fn groups_overview_says_when_there_is_nothing() {
        assert_eq!(
            groups_overview(&[], &[], &[], &[], &InboundPolicy::Auto),
            format!("{NO_GROUPS}\n{NO_OWNED_WORK}")
        );
    }

    #[test_case(&[], SubscriptionRequest::Browse; "no_arguments_browse")]
    #[test_case(&["subscribe", ADDED, SUBSCRIBED], SubscriptionRequest::Change(SubscriptionChange::Subscribe(words(&[ADDED, SUBSCRIBED]))); "subscribe_names_patterns")]
    #[test_case(&["unsubscribe", SUBSCRIBED], SubscriptionRequest::Change(SubscriptionChange::Unsubscribe(words(&[SUBSCRIBED]))); "unsubscribe_names_patterns")]
    #[test_case(&["broadcast", "on"], SubscriptionRequest::Change(SubscriptionChange::Broadcasts(true)); "broadcast_on")]
    #[test_case(&["broadcast", "off"], SubscriptionRequest::Change(SubscriptionChange::Broadcasts(false)); "broadcast_off")]
    #[test_case(&["broadcast", "maybe"], SubscriptionRequest::Usage; "broadcast_needs_on_or_off")]
    #[test_case(&["subscribe"], SubscriptionRequest::Usage; "subscribe_needs_a_pattern")]
    #[test_case(&["list"], SubscriptionRequest::Usage; "unknown_action")]
    fn topics_commands_name_one_subscription_change(args: &[&str], expected: SubscriptionRequest) {
        assert_eq!(subscription_request(&words(args)), expected);
    }

    #[test_case(&[], false, &format!("{NO_TOPICS} · {BROADCASTS_OFF}"); "nothing")]
    #[test_case(&[SUBSCRIBED, ADDED], true, &format!("{TOPICS_LABEL}{SUBSCRIBED}, {ADDED} · {BROADCASTS_ON}"); "topics_and_broadcasts")]
    fn subscription_summaries_name_topics_and_broadcasts(
        topics: &[&str],
        broadcasts: bool,
        expected: &str,
    ) {
        assert_eq!(subscriptions_summary(&words(topics), broadcasts), expected);
    }

    fn load() -> (Sender<Answer>, Option<Load<u64, ()>>) {
        let (sender, receiver) = flume::bounded(1);
        (
            sender,
            Some(Load {
                key: GENERATION,
                receiver,
                _task: smol::spawn(pending()),
            }),
        )
    }

    #[test_case(None, false, true; "local")]
    #[test_case(Some(false), false, false; "remote_workspace")]
    #[test_case(Some(true), true, true; "sandboxed")]
    #[test_case(Some(false), true, false; "remote_workspace_in_a_sandboxed_tui")]
    #[test_case(Some(true), false, true; "bound_to_a_sandbox_the_tui_left")]
    fn only_sessions_on_a_remote_workspace_list_nothing(
        binding: Option<bool>,
        sandboxed: bool,
        expected: bool,
    ) {
        let mut app = test_app();
        if let Some(sandbox) = binding {
            app.state.session = Arc::new(AppSession::new_with_workspace(
                MODEL,
                CWD,
                remote_binding(sandbox),
            ));
        }
        app.sandbox_live.name = sandboxed.then(|| SandboxName::parse(SANDBOX).unwrap());
        assert_eq!(lists_status(&app), expected);
    }

    fn todo_list(content: &str) -> ToolOutput {
        ToolOutput::TodoList(vec![TodoItem {
            content: content.into(),
            status: TodoStatus::InProgress,
            priority: TodoPriority::default(),
        }])
    }

    fn listed_todos(app: &App) -> Option<Vec<String>> {
        let todos = peer_status(app, PaneState::Working, Vec::new()).todos?;
        Some(todos.items.into_iter().map(|item| item.text).collect())
    }

    #[test]
    fn the_listed_status_tells_the_main_agents_todos_and_never_a_subagents() {
        let mut app = test_app();
        app.chats.push(subagent_chat());
        app.chats[1].handle_event(
            tool_done(SUBAGENT_TODO_CALL, TODO_TOOL, todo_list(SUBAGENT_TODO)),
            None,
        );
        assert_eq!(listed_todos(&app), None);

        app.chats[0].handle_event(
            tool_done(MAIN_TODO_CALL, TODO_TOOL, todo_list(MAIN_TODO)),
            None,
        );

        assert_eq!(listed_todos(&app), Some(vec![MAIN_TODO.to_owned()]));
    }

    #[test_case(|app| app.automatic_wakes_suppressed = true; "cancelled")]
    #[test_case(|app| app.cancelling_run = Some(1); "cancellation_in_flight")]
    #[test_case(|app| app.exit_request = ExitRequest::Reload; "reload")]
    #[test_case(|app| app.status = Status::error(ERROR.into()); "request_failure")]
    fn unsafe_runtime_blocks_peer_admission(block: fn(&mut App)) {
        let mut app = test_app();
        assert!(!peer_blocked(&app));
        block(&mut app);
        assert!(peer_blocked(&app));
    }

    #[test_case(Some(GENERATION), true; "current_question")]
    #[test_case(Some(GENERATION + 1), false; "another_question")]
    #[test_case(None, false; "nothing_wanted")]
    fn load_results_answer_only_the_question_asked(wanted: Option<u64>, accepted: bool) {
        let (sender, mut load) = load();
        sender.send(Ok(())).unwrap();
        let result = poll_load(&mut load, wanted.as_ref());
        assert_eq!(result.is_some(), accepted);
        assert!(load.is_none());
        assert!(poll_load(&mut load, wanted.as_ref()).is_none());
    }

    #[test_case(false; "pending")]
    #[test_case(true; "worker_disconnected")]
    fn pending_loads_are_nonblocking_and_report_worker_loss(disconnect: bool) {
        let (sender, mut load) = load();
        let sender = (!disconnect).then_some(sender);
        let result = poll_load(&mut load, Some(&GENERATION));
        if disconnect {
            assert_eq!(result.unwrap().1.unwrap_err(), LOAD_STOPPED);
            assert!(load.is_none());
        } else {
            assert!(result.is_none());
            assert!(load.is_some());
        }
        drop(sender);
    }

    #[test]
    fn loads_start_once_per_question_and_stop_when_unwanted() {
        let mut load: Option<Load<u64, ()>> = None;
        let mut started = Vec::new();
        for wanted in [
            Some(GENERATION),
            Some(GENERATION),
            Some(GENERATION + 1),
            None,
        ] {
            ensure_load(&mut load, wanted, |key| {
                started.push(*key);
                pending()
            });
            assert_eq!(load.as_ref().map(|load| load.key), wanted);
        }
        assert_eq!(started, [GENERATION, GENERATION + 1]);
    }

    #[test_case(None, Duration::ZERO, true; "first_poll")]
    #[test_case(Some(GENERATION), Duration::ZERO, false; "just_polled")]
    #[test_case(Some(GENERATION), HISTORY_POLL, true; "interval_elapsed")]
    #[test_case(Some(GENERATION - 1), Duration::ZERO, true; "reopened_manager")]
    fn history_version_polls_at_once_per_opening_then_every_interval(
        opening: Option<u64>,
        elapsed: Duration,
        due: bool,
    ) {
        let polled_at = Instant::now();
        let polled = opening.map(|opening| (opening, polled_at));
        assert_eq!(poll_due(polled, GENERATION, polled_at + elapsed), due);
    }

    #[test_case(0, 0, 1, Departure::OnlyTab; "the_only_tab")]
    #[test_case(1, 0, 3, Departure::Background; "a_background_tab")]
    #[test_case(2, 2, 3, Departure::Focused { next: 1 }; "the_focused_last_tab")]
    #[test_case(0, 0, 3, Departure::Focused { next: 1 }; "the_focused_first_tab")]
    fn a_taken_over_tab_leaves_the_other_tabs_open(
        index: usize,
        focused: usize,
        tabs: usize,
        expected: Departure,
    ) {
        assert_eq!(departure(index, focused, tabs), expected);
    }

    #[cfg(unix)]
    mod release {
        use std::fs;
        use std::sync::Arc;
        use std::thread;
        use std::time::{Duration, Instant, SystemTime};

        use caudra_agent::peers::{
            PeerHost, PeerPresence, PeerStatus, RELEASE_LIMIT, RELEASE_TIMED_OUT,
            RELEASE_UNSAVED_EDITS, ReleaseRequest, ReleaseStep, ReleaseWhen, UNKNOWN_SESSION,
        };
        use caudra_agent::session::control::ControlError;
        use caudra_providers::Message;
        use caudra_storage::StateDir;
        use caudra_storage::id::SessionId;
        use caudra_storage::sessions::{SessionLease, hold_lease_catalog};
        use caudra_terminal_host::status::PaneState;
        use caudra_workbench::{Workbench, WorkbenchStyles};
        use flume::{Receiver, Sender, TryRecvError};
        use tempfile::TempDir;
        use test_case::test_case;

        use super::super::super::tests::{
            NO_BACKGROUND, idle_runtime, idle_runtime_with_background, idle_runtime_with_context,
            open_a_permission_prompt, start_a_run,
        };
        use super::super::super::{SessionRuntime, SpawnCtx};
        use super::super::{
            RELEASE_RESET_LIMIT, RELEASE_TRANSITION, Release, ReleaseProgress, Stage,
            answer_once_stored, stored_write_version,
        };
        use crate::app::Msg;
        use crate::app::tests::gated_provider;
        use crate::components::Action;
        use crate::load_app_session;
        use crate::sandbox::transfer;
        use caudra_agent::session::persist::SessionWriter;

        const SAID: &str = "Fix the flaky build";
        const UNSAVED: &str = "an edit not yet saved";
        const SAVED_BYTES: &str = "saved on disk";
        const WAIT: Duration = Duration::from_secs(5);
        /// About as long as a commit took under disk load when a browser
        /// take-over failed, past the two seconds terminals once allowed.
        const SLOW_SAVE: Duration = Duration::from_secs(4);
        const NOT_HEARD: &str = "the terminal never heard the take-over";
        const CLOSE_UNFENCED: &str =
            "a tab closing for a take-over must refuse work as closed before its runtime stops";
        const EXIT_UNFENCED: &str =
            "a tab exit closes must refuse work as closed before its runtime stops";
        const NOT_SAVED: &str = "the session's save never landed";
        const NOT_PAUSED: &str = "the storage writer never paused";
        const STILL_SAVING: &str = "the take-over did not wait on the save it started";
        const BLOCKED_ON_SAVE: &str = "the take-over held up the loop until its save ended";
        const NOT_REPLACING: &str = "the only tab did not wait for a fresh session";
        const NOT_RESERVED: &str = "the fresh session for the only tab was never reserved";
        const BLOCKED_ON_RESERVE: &str =
            "the take-over held up the loop until the fresh session was reserved";
        const CATALOG_NOT_HELD: &str = "the lease catalog was never held";
        const LEASE_KEPT: &str = "the fresh session's lease was never let go of";
        const LEASE_POLL: Duration = Duration::from_millis(10);
        const LET_GO_PROMPTLY: Duration = Duration::from_secs(1);
        const BLOCKED_ON_LET_GO: &str =
            "ending the take-over held up the loop until the fresh session's lease was let go of";
        const NOT_RESET: &str = "resetting the session started no fresh session";
        const BLOCKED_ON_DEPARTING: &str =
            "starting a fresh session held up the loop until the departing lease was let go of";
        const DEPARTING_KEPT: &str = "the departing session's lease was never let go of";
        const REOPEN_RACED_RELEASE: &str =
            "reopening a replaced session found its lease not yet let go of";
        const BLOCKED_ON_RETIRING: &str =
            "closing a tab taken over held up the loop until its lease was let go of";
        const RETIRING_KEPT: &str = "the lease of a tab taken over was never let go of";
        const RESERVE_UNBOUNDED: &str =
            "reserving the fresh session waited on the lease lock past the take-over's wait";
        const NOT_CLOSED: &str = "the take-over never closed the only tab";
        const ANSWERED_BEFORE_STORED: &str =
            "the taker heard the write version before the last save was stored";
        const NOT_ANSWERED: &str = "the taker never heard the take-over's answer";
        const ANSWERED_BEFORE_FREE: &str =
            "the taker heard the answer while the session's lease was still held";
        const TAKER_FOUND_IT_HELD: &str = "the taker found the session still leased once answered";
        const BACKGROUND_TASK: &str = "nightly-audit";
        const CANCELLED_STATE: &str = "cancelled";
        const NOT_ADMITTED: &str = "the background task was never admitted";
        const CHILD_NEVER_ASKED: &str = "the background task never asked its model";
        /// How long an answer must keep waiting while another process holds the lock every
        /// lease takes.
        const LOCK_HELD_FOR: Duration = Duration::from_secs(1);

        type Answer = Receiver<Result<Option<i64>, String>>;

        /// A take-over another process asks of a session this terminal lists,
        /// as the terminal hears it.
        struct TakeOver {
            request: ReleaseRequest,
            _answer: Answer,
            _presence: PeerPresence,
            _host: PeerHost,
        }

        fn take_over(runtime: &SessionRuntime, when: ReleaseWhen) -> TakeOver {
            let host = PeerHost::listed().unwrap();
            let mut presence = host.show(runtime.id()).unwrap();
            presence.report(PeerStatus::new(PaneState::Idle, Vec::new(), Vec::new()));
            let releases = host.take_releases();
            let (request, answer) =
                ReleaseRequest::new(runtime.id(), when, SystemTime::now() + WAIT);
            host.hand_release(request).unwrap();
            let request = releases.recv_timeout(WAIT).expect(NOT_HEARD);
            TakeOver {
                request,
                _answer: answer,
                _presence: presence,
                _host: host,
            }
        }

        /// A take-over of `runtime`'s session as `when` says, which its asker
        /// waits on while the answer is held.
        fn asked(runtime: &SessionRuntime, when: ReleaseWhen) -> (Release, Answer) {
            let (request, answer) =
                ReleaseRequest::new(runtime.id(), when, SystemTime::now() + WAIT);
            (Release::new(request), answer)
        }

        #[test_case(ReleaseWhen::Idle; "idle")]
        #[test_case(ReleaseWhen::Now; "now")]
        fn private_tabs_refuse_peer_release_without_naming_privacy(when: ReleaseWhen) {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (release, answer) = asked(&runtime, when);
            runtime.lease.set_private(true).unwrap();
            assert!(matches!(
                runtime.advance_release(release, None, false),
                ReleaseProgress::Ended
            ));
            assert_eq!(answer.try_recv(), Ok(Err(UNKNOWN_SESSION.into())));
            assert!(SessionLease::acquire(&ctx.storage, runtime.id()).is_err());
            runtime.handles.cancel();
        }

        /// Holds the writer on a job of its own until the sender sends.
        pub(super) fn pause(writer: &SessionWriter) -> Sender<()> {
            let (entered, on_entered) = flume::bounded(1);
            let (resume, resumed) = flume::bounded(1);
            writer.delete(SessionId::generate(), move |_| {
                entered.send(()).unwrap();
                let _ = resumed.recv_timeout(WAIT);
            });
            on_entered.recv_timeout(WAIT).expect(NOT_PAUSED);
            resume
        }

        /// Waits until the save `release` started is stored, keeping its
        /// result for the release to read.
        fn landed(release: &mut Release) {
            let Stage::Saving(saving) = &mut release.stage else {
                panic!("{STILL_SAVING}");
            };
            let stored = saving.done.recv_timeout(WAIT).expect(NOT_SAVED);
            let (done, result) = flume::bounded(1);
            done.send(stored).unwrap();
            saving.done = result.into();
        }

        /// Waits until the fresh session `release` reserves for the only tab
        /// has its lease, left for the release to read.
        fn reserved(release: &Release) {
            let Stage::Replacing(replacing) = &release.stage else {
                panic!("{NOT_REPLACING}");
            };
            let until = Instant::now() + WAIT;
            while !replacing.reservation.lease.landed() {
                assert!(Instant::now() < until, "{NOT_RESERVED}");
                thread::sleep(LEASE_POLL);
            }
        }

        /// The fresh session `release` reserves for the only tab.
        fn replacement(release: &Release) -> SessionId {
            let Stage::Replacing(replacing) = &release.stage else {
                panic!("{NOT_REPLACING}");
            };
            replacing.reservation.session.id
        }

        /// Holds the lock every lease takes, as a stalled process would,
        /// until the sender sends, or for [`WAIT`] at most, so a loop that
        /// waits on it still ends.
        fn hold_catalog(storage: &StateDir) -> Sender<()> {
            let (held, on_held) = flume::bounded(1);
            let (release, released) = flume::bounded::<()>(1);
            let storage = storage.clone();
            thread::spawn(move || {
                let _catalog = hold_lease_catalog(&storage).unwrap();
                held.send(()).unwrap();
                let _ = released.recv_timeout(WAIT);
            });
            on_held.recv_timeout(WAIT).expect(CATALOG_NOT_HELD);
            release
        }

        /// Whether `id`'s lease comes free within [`WAIT`].
        fn freed(storage: &StateDir, id: SessionId) -> bool {
            let until = Instant::now() + WAIT;
            while Instant::now() < until {
                if SessionLease::acquire(storage, id).is_ok() {
                    return true;
                }
                thread::sleep(LEASE_POLL);
            }
            false
        }

        fn pending(progress: ReleaseProgress) -> (Release, Vec<Action>) {
            match progress {
                ReleaseProgress::Pending(release, actions) => (release, actions),
                ReleaseProgress::Close(..) => panic!("the take-over closed the session"),
                ReleaseProgress::Ended => panic!("the take-over ended"),
            }
        }

        fn unsaved_edit(runtime: &mut SessionRuntime, directory: &TempDir) {
            let path = directory.path().join("local.txt");
            fs::write(&path, SAVED_BYTES).unwrap();
            runtime.app.workbench = Workbench::open_local_source(
                WorkbenchStyles::default(),
                &path,
                None,
                &(),
                |_, _, _| Ok(()),
            )
            .unwrap();
            assert!(runtime.app.workbench.paste(UNSAVED));
        }

        #[test_case(ReleaseWhen::Idle, |_| {}, ReleaseStep::Close; "idle_saves_a_settled_session")]
        #[test_case(ReleaseWhen::Idle, start_a_run, ReleaseStep::Wait; "idle_waits_for_the_turn")]
        #[test_case(ReleaseWhen::Idle, open_a_permission_prompt, ReleaseStep::Wait; "idle_waits_on_an_approval")]
        #[test_case(ReleaseWhen::Now, start_a_run, ReleaseStep::Cancel; "now_cancels_the_turn")]
        #[test_case(ReleaseWhen::Now, open_a_permission_prompt, ReleaseStep::Cancel; "now_cancels_an_approval")]
        #[test_case(ReleaseWhen::Now, |_| {}, ReleaseStep::Close; "now_saves_a_settled_session")]
        fn a_take_over_waits_cancels_or_saves_as_the_session_allows(
            when: ReleaseWhen,
            change: fn(&mut SessionRuntime),
            expected: ReleaseStep,
        ) {
            let (_ctx, mut runtime) = idle_runtime();
            change(&mut runtime);
            let take_over = take_over(&runtime, when);

            let (release, actions) =
                pending(runtime.advance_release(Release::new(take_over.request), None, false));

            assert_eq!(
                matches!(release.stage, Stage::Saving(_)),
                expected == ReleaseStep::Close
            );
            assert_eq!(
                matches!(actions.as_slice(), [Action::CancelAgent { .. }]),
                expected == ReleaseStep::Cancel
            );
            runtime.handles.cancel();
        }

        #[test]
        fn a_session_let_go_is_stored_with_its_last_change() {
            let (mut runtime, _ctx) = idle_runtime_with_context();
            let storage = runtime.app.storage.clone();
            runtime.app.input_box.set_input(SAID.into());
            let (release, _answer) = asked(&runtime, ReleaseWhen::Idle);

            let (mut release, _) = pending(runtime.advance_release(release, None, false));
            landed(&mut release);
            let progress = runtime.advance_release(release, None, false);

            assert!(matches!(progress, ReleaseProgress::Close(..)));
            let stored = load_app_session(runtime.id(), &storage).unwrap();
            assert_eq!(stored.meta.input_draft.as_deref(), Some(SAID));
            assert!(
                stored_write_version(&storage, runtime.id())
                    .unwrap()
                    .is_some()
            );
            runtime.handles.cancel();
        }

        /// The save runs while the loop goes on, so other tabs keep taking
        /// events; a take-over given up before it is stored leaves the
        /// session here, its id and lease as they were.
        #[test]
        fn a_take_over_given_up_during_the_save_leaves_the_session_here() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (_other_ctx, mut other) = idle_runtime();
            let (id, lease) = (runtime.id(), Arc::clone(&runtime.lease));
            let (release, answer) = asked(&runtime, ReleaseWhen::Now);
            let resume = pause(&ctx.storage_writer);

            let (mut release, _) = pending(runtime.advance_release(release, None, false));
            let Stage::Saving(saving) = &release.stage else {
                panic!("{STILL_SAVING}");
            };
            assert!(
                matches!(saving.done.try_recv(), Err(TryRecvError::Empty)),
                "{BLOCKED_ON_SAVE}"
            );
            other.app.update(Msg::Paste(SAID.into()));
            assert_eq!(other.app.active_input_text(), SAID);
            drop(answer);
            resume.send(()).unwrap();
            landed(&mut release);
            let progress = runtime.advance_release(release, None, false);

            assert!(matches!(progress, ReleaseProgress::Ended));
            assert_eq!(runtime.id(), id);
            assert!(Arc::ptr_eq(&runtime.lease, &lease));
            runtime.handles.cancel();
            other.handles.cancel();
        }

        /// A take-over asked at `asked_at` with the longest deadline a
        /// terminal accepts, its last save held until the sender sends.
        fn held_save(
            runtime: &mut SessionRuntime,
            ctx: &SpawnCtx,
            asked_at: SystemTime,
        ) -> (Release, Answer, Sender<()>) {
            let (request, answer) =
                ReleaseRequest::new(runtime.id(), ReleaseWhen::Now, asked_at + RELEASE_LIMIT);
            let resume = pause(&ctx.storage_writer);
            let (release, _) =
                pending(runtime.advance_release_at(Release::new(request), None, false, asked_at));
            (release, answer, resume)
        }

        /// The last save is waited for as long as the asker waits, so one
        /// the disk holds up for seconds still lets the session go.
        #[test]
        fn a_save_held_up_for_seconds_lets_go_within_the_deadline() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let asked_at = SystemTime::now();
            let (release, answer, resume) = held_save(&mut runtime, &ctx, asked_at);

            let (mut release, _) =
                pending(runtime.advance_release_at(release, None, false, asked_at + SLOW_SAVE));
            assert!(matches!(release.stage, Stage::Saving(_)), "{STILL_SAVING}");
            resume.send(()).unwrap();
            landed(&mut release);
            let progress = runtime.advance_release_at(release, None, false, asked_at + SLOW_SAVE);

            let ReleaseProgress::Close(request, None) = progress else {
                panic!("{NOT_CLOSED}");
            };
            answer_once_stored(request, runtime.retire(), &ctx);
            let answered = answer.recv_timeout(WAIT).expect(NOT_ANSWERED);
            assert!(matches!(answered, Ok(Some(_))));
        }

        /// A save still under way at the deadline keeps the session here,
        /// answering as a terminal that did not let go in time.
        #[test]
        fn a_save_outlasting_the_deadline_keeps_the_session_here() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (id, lease) = (runtime.id(), Arc::clone(&runtime.lease));
            let asked_at = SystemTime::now();
            let (release, answer, resume) = held_save(&mut runtime, &ctx, asked_at);

            let progress =
                runtime.advance_release_at(release, None, false, asked_at + RELEASE_LIMIT);

            assert!(matches!(progress, ReleaseProgress::Ended));
            assert_eq!(answer.try_recv(), Ok(Err(RELEASE_TIMED_OUT.into())));
            assert_eq!(runtime.id(), id);
            assert!(Arc::ptr_eq(&runtime.lease, &lease));
            resume.send(()).unwrap();
            runtime.handles.cancel();
        }

        /// What landed before the deadline but is looked at only after it
        /// closes nothing: the tab, the only one included, stays, answering
        /// as a terminal that did not let go in time.
        #[test_case(false ; "a_tab_among_others")]
        #[test_case(true ; "the_only_tab")]
        fn what_lands_before_the_deadline_closes_nothing_after_it(only_tab: bool) {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (id, lease) = (runtime.id(), Arc::clone(&runtime.lease));
            let asked_at = SystemTime::now();
            let past_deadline = asked_at + RELEASE_LIMIT;
            let (mut release, answer, resume) = held_save(&mut runtime, &ctx, asked_at);
            resume.send(()).unwrap();
            landed(&mut release);
            if only_tab {
                let before_deadline = past_deadline - SLOW_SAVE;
                (release, _) =
                    pending(runtime.advance_release_at(release, None, true, before_deadline));
                reserved(&release);
            }

            let progress = runtime.advance_release_at(release, None, only_tab, past_deadline);

            assert!(matches!(progress, ReleaseProgress::Ended));
            assert_eq!(answer.try_recv(), Ok(Err(RELEASE_TIMED_OUT.into())));
            assert_eq!(runtime.id(), id);
            assert!(Arc::ptr_eq(&runtime.lease, &lease));
            runtime.handles.cancel();
        }

        /// Unsaved workbench edits keep the session here: a take-over once
        /// the turn ends waits until its asker gives up, one now is refused
        /// with why, and the edit stays.
        #[test_case(ReleaseWhen::Idle ; "idle_waits")]
        #[test_case(ReleaseWhen::Now ; "now_is_refused")]
        fn unsaved_workbench_edits_keep_the_session_here(when: ReleaseWhen) {
            let directory = tempfile::tempdir().unwrap();
            let (_ctx, mut runtime) = idle_runtime();
            unsaved_edit(&mut runtime, &directory);
            let id = runtime.id();
            let (release, answer) = asked(&runtime, when);

            let progress = runtime.advance_release(release, None, false);

            match when {
                ReleaseWhen::Idle => {
                    let (release, _) = pending(progress);
                    assert!(matches!(release.stage, Stage::Asked));
                    drop(answer);
                    let progress = runtime.advance_release(release, None, false);
                    assert!(matches!(progress, ReleaseProgress::Ended));
                }
                ReleaseWhen::Now => {
                    assert!(matches!(progress, ReleaseProgress::Ended));
                    assert_eq!(answer.try_recv(), Ok(Err(RELEASE_UNSAVED_EDITS.into())));
                }
            }
            assert_eq!(runtime.id(), id);
            assert!(runtime.app.workbench_blocks_workspace_change());
            runtime.handles.cancel();
        }

        /// A transfer or workspace change under way keeps the session here,
        /// its turn running: a take-over once the turn ends waits, one now
        /// is refused with why.
        #[test_case(ReleaseWhen::Idle, true ; "idle_waits_on_a_transfer")]
        #[test_case(ReleaseWhen::Now, true ; "now_is_refused_during_a_transfer")]
        #[test_case(ReleaseWhen::Idle, false ; "idle_waits_on_a_workspace_change")]
        #[test_case(ReleaseWhen::Now, false ; "now_is_refused_during_a_workspace_change")]
        fn a_change_under_way_keeps_the_session_here(when: ReleaseWhen, transferring: bool) {
            let (_ctx, mut runtime) = idle_runtime();
            start_a_run(&mut runtime);
            let (id, lease) = (runtime.id(), Arc::clone(&runtime.lease));
            let _transfer = transferring.then(transfer::hold_active);
            let transition = (!transferring).then_some(RELEASE_TRANSITION);
            let (release, answer) = asked(&runtime, when);

            let progress = runtime.advance_release(release, transition, false);

            match when {
                ReleaseWhen::Idle => {
                    let (release, actions) = pending(progress);
                    assert!(matches!(release.stage, Stage::Asked) && actions.is_empty());
                    assert!(answer.is_empty());
                }
                ReleaseWhen::Now => {
                    assert!(matches!(progress, ReleaseProgress::Ended));
                    assert!(answer.try_recv().unwrap().is_err());
                }
            }
            assert_eq!(runtime.id(), id);
            assert!(Arc::ptr_eq(&runtime.lease, &lease));
            assert!(!runtime.handles.is_finished());
            runtime.handles.cancel();
        }

        /// What comes to keep the session here while its last save is
        /// stored keeps it as it would have before: a take-over once the
        /// turn ends waits, one now is refused with why, and the tab, its
        /// draft, id, lease and agent stay as they were.
        #[test_case(ReleaseWhen::Idle, true ; "idle_waits_on_an_edit_made_during_the_save")]
        #[test_case(ReleaseWhen::Now, true ; "now_is_refused_for_an_edit_made_during_the_save")]
        #[test_case(ReleaseWhen::Idle, false ; "idle_waits_on_a_transfer_started_during_the_save")]
        #[test_case(ReleaseWhen::Now, false ; "now_is_refused_for_a_transfer_started_during_the_save")]
        fn what_comes_to_keep_the_session_during_its_save_keeps_it_here(
            when: ReleaseWhen,
            editing: bool,
        ) {
            let directory = tempfile::tempdir().unwrap();
            let (_ctx, mut runtime) = idle_runtime();
            runtime.app.update(Msg::Paste(SAID.into()));
            let (id, lease) = (runtime.id(), Arc::clone(&runtime.lease));
            let (release, answer) = asked(&runtime, when);

            let (mut release, _) = pending(runtime.advance_release(release, None, false));
            let _transfer = (!editing).then(transfer::hold_active);
            if editing {
                unsaved_edit(&mut runtime, &directory);
            }
            landed(&mut release);
            let progress = runtime.advance_release(release, None, false);

            match when {
                ReleaseWhen::Idle => {
                    let (release, _) = pending(progress);
                    assert!(matches!(release.stage, Stage::Asked));
                    assert!(answer.is_empty());
                }
                ReleaseWhen::Now => {
                    assert!(matches!(progress, ReleaseProgress::Ended));
                    let refused = answer.try_recv().unwrap().unwrap_err();
                    if editing {
                        assert_eq!(refused, RELEASE_UNSAVED_EDITS);
                    }
                }
            }
            assert_eq!(runtime.id(), id);
            assert!(Arc::ptr_eq(&runtime.lease, &lease));
            assert_eq!(runtime.app.active_input_text(), SAID);
            assert_eq!(runtime.app.workbench_blocks_workspace_change(), editing);
            assert!(!runtime.handles.is_finished());
            runtime.handles.cancel();
        }

        /// A draft typed into the tab once its last save is stored, before
        /// the take-over hears so, is saved too before the session goes.
        #[test]
        fn a_draft_typed_after_the_save_landed_is_saved_before_the_session_goes() {
            let (_ctx, mut runtime) = idle_runtime();
            let storage = runtime.app.storage.clone();
            runtime
                .app
                .state
                .session_mut()
                .replace_messages(crate::history_items(&[Message::user(SAID.into())]));
            let (release, _answer) = asked(&runtime, ReleaseWhen::Idle);

            let (mut release, _) = pending(runtime.advance_release(release, None, false));
            landed(&mut release);
            runtime.app.update(Msg::Paste(UNSAVED.into()));
            let (release, _) = pending(runtime.advance_release(release, None, false));
            let (mut release, _) = pending(runtime.advance_release(release, None, false));
            landed(&mut release);
            let progress = runtime.advance_release(release, None, false);

            assert!(matches!(progress, ReleaseProgress::Close(..)));
            let stored = load_app_session(runtime.id(), &storage).unwrap();
            assert_eq!(stored.meta.input_draft.as_deref(), Some(UNSAVED));
            runtime.handles.cancel();
        }

        /// The only tab gives way to a fresh session reserved off the loop.
        #[test]
        fn the_only_tab_gives_way_to_a_session_reserved_for_it() {
            let (_ctx, mut runtime) = idle_runtime();
            let (release, _answer) = asked(&runtime, ReleaseWhen::Idle);

            let (mut release, _) = pending(runtime.advance_release(release, None, true));
            landed(&mut release);
            let (release, _) = pending(runtime.advance_release(release, None, true));
            reserved(&release);
            let progress = runtime.advance_release(release, None, true);

            assert!(matches!(progress, ReleaseProgress::Close(_, Some(_))));
            runtime.handles.cancel();
        }

        /// The taker hears the write version only once the save the only tab
        /// gives way with is stored, so reading the session at that version
        /// finds it. The draft typed once the take-over closed stands for
        /// what the session changed since its release save.
        #[test]
        fn a_taker_reading_at_the_reported_version_sees_the_last_save() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (storage, id) = (runtime.app.storage.clone(), runtime.id());
            runtime
                .app
                .state
                .session_mut()
                .replace_messages(crate::history_items(&[Message::user(SAID.into())]));
            let (release, answer) = asked(&runtime, ReleaseWhen::Idle);
            let (mut release, _) = pending(runtime.advance_release(release, None, true));
            landed(&mut release);
            let (release, _) = pending(runtime.advance_release(release, None, true));
            reserved(&release);
            let ReleaseProgress::Close(request, Some(replacement)) =
                runtime.advance_release(release, None, true)
            else {
                panic!("{NOT_CLOSED}");
            };
            runtime.app.update(Msg::Paste(UNSAVED.into()));

            let (mut actions, free) = runtime.give_way(replacement, &ctx).unwrap();
            let Some(Action::NewSession(fresh)) = actions.pop() else {
                panic!("{NOT_RESET}");
            };
            runtime.start_new_session(fresh, &ctx);
            runtime.finish_step(&ctx).unwrap();
            let resume = pause(&ctx.storage_writer);
            answer_once_stored(request, free, &ctx);
            assert!(answer.is_empty(), "{ANSWERED_BEFORE_STORED}");
            resume.send(()).unwrap();
            let reported = answer.recv_timeout(WAIT).expect(NOT_ANSWERED).unwrap();

            let stored = load_app_session(id, &storage).unwrap();
            assert_eq!(stored.meta.input_draft.as_deref(), Some(UNSAVED));
            assert_eq!(reported, stored.persisted_write_version());
            runtime.handles.cancel();
        }

        /// A tab of several moved to the server answers only once its
        /// session's runtime has stopped and let go of the lease, which waits
        /// on the lock every lease takes while another process holds it, so
        /// the taker finds the session free to lease.
        #[test]
        fn a_tab_moved_to_the_server_answers_once_its_runtime_let_go() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (storage, id) = (runtime.app.storage.clone(), runtime.id());
            let (release, answer) = asked(&runtime, ReleaseWhen::Idle);
            let (mut release, _) = pending(runtime.advance_release(release, None, false));
            landed(&mut release);
            let ReleaseProgress::Close(request, None) =
                runtime.advance_release(release, None, false)
            else {
                panic!("{NOT_CLOSED}");
            };
            let catalog = hold_catalog(&storage);

            answer_once_stored(request, runtime.retire(), &ctx);
            let answered_while_locked = answer.recv_timeout(LOCK_HELD_FOR).is_ok();
            let _ = catalog.send(());
            let answered = answer.recv_timeout(WAIT).expect(NOT_ANSWERED);
            let leased_again = SessionLease::acquire(&storage, id).is_ok();

            assert!(!answered_while_locked, "{ANSWERED_BEFORE_FREE}");
            assert!(matches!(answered, Ok(Some(_))), "{answered:?}");
            assert!(leased_again, "{TAKER_FOUND_IT_HELD}");
        }

        /// A tab moved to the server now cancels the background tasks it runs, as closing the
        /// tab does, rather than leaving them interrupted for the server to resume
        /// (FU-MOVEHANDOVER).
        #[test]
        fn a_tab_moved_to_the_server_now_cancels_its_background_tasks() {
            let (mut runtime, ctx) = idle_runtime_with_background();
            let background = runtime.handles.background().expect(NO_BACKGROUND);
            runtime.app.checkpoint_now();
            let stored = runtime.app.save_answered().recv_timeout(WAIT);
            assert!(matches!(stored, Ok(Ok(_))), "{NOT_SAVED}");
            let (provider, child) = gated_provider();
            let task = smol::block_on(background.admit_for_test(BACKGROUND_TASK, provider))
                .expect(NOT_ADMITTED);
            child.requests.recv_timeout(WAIT).expect(CHILD_NEVER_ASKED);
            let (mut release, answer) = asked(&runtime, ReleaseWhen::Now);
            let until = Instant::now() + WAIT;

            let request = loop {
                assert!(Instant::now() < until, "{NOT_CLOSED}");
                let (pending, actions) = match runtime.advance_release(release, None, false) {
                    ReleaseProgress::Close(request, None) => break request,
                    ReleaseProgress::Pending(pending, actions) => (pending, actions),
                    ReleaseProgress::Close(_, Some(_)) | ReleaseProgress::Ended => {
                        panic!("{NOT_CLOSED}")
                    }
                };
                release = pending;
                for action in actions {
                    if let Action::CancelAgent { run_id } = action {
                        runtime.cancel_run(run_id);
                    }
                }
                match release.stage {
                    Stage::Saving(_) => landed(&mut release),
                    _ => thread::sleep(LEASE_POLL),
                }
            };
            answer_once_stored(request, runtime.retire(), &ctx);
            let answered = answer.recv_timeout(WAIT).expect(NOT_ANSWERED);
            let state = background.status(&task).map(|card| card.state);

            assert!(matches!(answered, Ok(Some(_))), "{answered:?}");
            assert_eq!(state.as_deref(), Ok(CANCELLED_STATE));
        }

        /// The only tab moved to the server answers only once the session it
        /// gave way with is free to lease, which waits on the lock every
        /// lease takes while another process holds it.
        #[test]
        fn the_only_tab_moved_to_the_server_answers_once_its_lease_is_free() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (storage, id) = (runtime.app.storage.clone(), runtime.id());
            let (release, answer) = asked(&runtime, ReleaseWhen::Idle);
            let (mut release, _) = pending(runtime.advance_release(release, None, true));
            landed(&mut release);
            let (release, _) = pending(runtime.advance_release(release, None, true));
            reserved(&release);
            let ReleaseProgress::Close(request, Some(replacement)) =
                runtime.advance_release(release, None, true)
            else {
                panic!("{NOT_CLOSED}");
            };
            let catalog = hold_catalog(&storage);

            let (mut actions, free) = runtime.give_way(replacement, &ctx).unwrap();
            let Some(Action::NewSession(fresh)) = actions.pop() else {
                panic!("{NOT_RESET}");
            };
            runtime.start_new_session(fresh, &ctx);
            runtime.finish_step(&ctx).unwrap();
            answer_once_stored(request, free, &ctx);
            let answered_while_locked = answer.recv_timeout(LOCK_HELD_FOR).is_ok();
            let _ = catalog.send(());
            let answered = answer.recv_timeout(WAIT).expect(NOT_ANSWERED);
            let leased_again = SessionLease::acquire(&storage, id).is_ok();

            assert!(!answered_while_locked, "{ANSWERED_BEFORE_FREE}");
            assert!(matches!(answered, Ok(Some(_))), "{answered:?}");
            assert!(leased_again, "{TAKER_FOUND_IT_HELD}");
            runtime.handles.cancel();
        }

        /// The only tab waits for its fresh session without holding up the
        /// loop, so other tabs keep taking events while another process
        /// holds the lock every lease takes. A take-over given up meanwhile,
        /// before the fresh session is reserved or once it is, leaves the
        /// tab, its id and lease as they were, and lets the fresh session's
        /// lease go.
        #[test_case(false ; "given_up_while_reserving")]
        #[test_case(true ; "given_up_once_reserved")]
        fn the_only_tab_waits_for_its_replacement_off_the_loop(landed_first: bool) {
            let (_ctx, mut runtime) = idle_runtime();
            let (_other_ctx, mut other) = idle_runtime();
            let storage = runtime.app.storage.clone();
            let (id, lease) = (runtime.id(), Arc::clone(&runtime.lease));
            let (release, answer) = asked(&runtime, ReleaseWhen::Now);

            let (mut release, _) = pending(runtime.advance_release(release, None, true));
            landed(&mut release);
            let catalog = hold_catalog(&storage);
            let (release, _) = pending(runtime.advance_release(release, None, true));
            let replacement = replacement(&release);
            let Stage::Replacing(replacing) = &release.stage else {
                panic!("{NOT_REPLACING}");
            };
            assert!(
                !replacing.reservation.lease.landed(),
                "{BLOCKED_ON_RESERVE}"
            );
            other.app.update(Msg::Paste(SAID.into()));
            assert_eq!(other.app.active_input_text(), SAID);
            drop(answer);
            if landed_first {
                catalog.send(()).unwrap();
                reserved(&release);
            }
            let progress = runtime.advance_release(release, None, true);
            let _ = catalog.send(());

            assert!(matches!(progress, ReleaseProgress::Ended));
            assert_eq!(runtime.id(), id);
            assert!(Arc::ptr_eq(&runtime.lease, &lease));
            assert!(freed(&storage, replacement), "{LEASE_KEPT}");
            runtime.handles.cancel();
            other.handles.cancel();
        }

        /// The fresh session's lease is waited for no longer than the
        /// take-over waits for it, so a lock another process keeps leaves
        /// no thread behind waiting on it.
        #[test]
        fn reserving_the_fresh_session_gives_up_in_time() {
            let (_ctx, mut runtime) = idle_runtime();
            let storage = runtime.app.storage.clone();
            let (release, _answer) = asked(&runtime, ReleaseWhen::Now);
            let (mut release, _) = pending(runtime.advance_release(release, None, true));
            landed(&mut release);
            let catalog = hold_catalog(&storage);

            let (release, _) = pending(runtime.advance_release(release, None, true));
            let Stage::Replacing(replacing) = &release.stage else {
                panic!("{NOT_REPLACING}");
            };
            let until = Instant::now() + RELEASE_RESET_LIMIT + LET_GO_PROMPTLY;
            while !replacing.reservation.lease.landed() && Instant::now() < until {
                thread::sleep(LEASE_POLL);
            }
            let gave_up = matches!(replacing.reservation.lease.try_take(), Ok(Err(_)));
            let _ = catalog.send(());

            assert!(gave_up, "{RESERVE_UNBOUNDED}");
            runtime.handles.cancel();
        }

        /// A tab that starts a fresh session, as `/new` and the only tab of a
        /// session taken over do, lets go of the departing session's lease
        /// off the loop, even once the retiring agent let go of its share,
        /// so starting it never waits on the lock every lease takes, which
        /// another process holds meanwhile, and the lease frees once that
        /// lock does.
        #[test]
        fn a_fresh_session_lets_go_of_the_departing_lease_off_the_loop() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let storage = runtime.app.storage.clone();
            let Some(Action::NewSession(fresh)) = runtime.app.reset_session().pop() else {
                panic!("{NOT_RESET}");
            };
            let departing = SessionId::generate();
            runtime.lease = Arc::new(SessionLease::acquire(&storage, departing).unwrap());
            let catalog = hold_catalog(&storage);

            let started = Instant::now();
            runtime.start_new_session(fresh, &ctx);
            runtime.finish_step(&ctx).unwrap();
            let started_within = started.elapsed();
            let _ = catalog.send(());

            assert!(started_within < LET_GO_PROMPTLY, "{BLOCKED_ON_DEPARTING}");
            assert!(freed(&storage, departing), "{DEPARTING_KEPT}");
            runtime.handles.cancel();
        }

        /// Reopening a session a fresh one replaced waits until the tab and the
        /// runtime it ran on have let go of its lease off the loop, rather than
        /// finding it still open in this process.
        #[test]
        fn reopening_a_replaced_session_waits_for_its_release() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let storage = runtime.app.storage.clone();
            let replaced = runtime.id();
            let Some(Action::NewSession(fresh)) = runtime.app.reset_session().pop() else {
                panic!("{NOT_RESET}");
            };
            let catalog = hold_catalog(&storage);
            runtime.start_new_session(fresh, &ctx);
            runtime.finish_step(&ctx).unwrap();
            let _ = catalog.send(());

            ctx.releases.settle(replaced);

            assert!(
                SessionLease::acquire(&storage, replaced).is_ok(),
                "{REOPEN_RACED_RELEASE}"
            );
            runtime.handles.cancel();
        }

        /// A tab of several closing for the process taking its session over
        /// lets go of the session's lease off the loop, even once its agent
        /// ended and let go of its share, so closing it never waits on the
        /// lock every lease takes, which another process holds meanwhile,
        /// and the lease frees once that lock does.
        #[test]
        fn a_tab_taken_over_lets_go_of_its_lease_off_the_loop() {
            let (mut runtime, _ctx) = idle_runtime_with_context();
            let storage = runtime.app.storage.clone();
            let retiring = SessionId::generate();
            runtime.lease = Arc::new(SessionLease::acquire(&storage, retiring).unwrap());
            let catalog = hold_catalog(&storage);

            let started = Instant::now();
            runtime.retire().detach();
            let retired_within = started.elapsed();
            let _ = catalog.send(());

            assert!(retired_within < LET_GO_PROMPTLY, "{BLOCKED_ON_RETIRING}");
            assert!(freed(&storage, retiring), "{RETIRING_KEPT}");
        }

        /// Work reaching a tab's session once the tab closed for a take-over, while its
        /// runtime still stops, gets what a closed tab answers and queues nothing.
        #[test]
        fn a_prompt_sent_at_the_close_point_gets_what_a_closed_tab_answers() {
            let (runtime, _ctx) = idle_runtime_with_context();
            let queue = runtime.handles.queue.clone();

            runtime.retire().detach();
            let compacted = queue.compact(None, None);

            assert!(
                matches!(compacted, Err(ControlError::Closed)),
                "{compacted:?}"
            );
            assert!(
                matches!(queue.refusal(), Some(ControlError::Closed)),
                "{CLOSE_UNFENCED}"
            );
            assert!(queue.entries().is_empty());
        }

        /// Work reaching a tab's session once exit began closing it, while its runtime still
        /// stops, gets what a closed tab answers and queues nothing.
        #[test]
        fn a_prompt_sent_as_exit_closes_a_tab_gets_what_a_closed_tab_answers() {
            let (runtime, _ctx) = idle_runtime_with_context();
            let queue = runtime.handles.queue.clone();

            let (closing, _fence, _events) = runtime.handles.into_task_and_events();
            let compacted = queue.compact(None, None);
            smol::block_on(closing);

            assert!(
                matches!(compacted, Err(ControlError::Closed)),
                "{EXIT_UNFENCED}: {compacted:?}"
            );
            assert!(queue.entries().is_empty());
        }

        /// How a take-over ends whose fresh session's lease came but was
        /// never read.
        enum Unread {
            /// Dropped once the loop last looked for the lease.
            Dropped,
            /// Refused, as the loop does once its session moved.
            Discarded,
            /// Left pending as the loop exits.
            LoopExited,
        }

        /// A fresh session's lease that came but was never read is let go
        /// of off the loop however its take-over ends, so ending it never
        /// waits on the lock every lease takes, which another process holds
        /// meanwhile, and the lease frees once that lock does.
        #[test_case(Unread::Dropped ; "dropped_after_the_loop_last_looked")]
        #[test_case(Unread::Discarded ; "discarded_for_a_session_that_moved")]
        #[test_case(Unread::LoopExited ; "left_as_the_loop_exits")]
        fn an_unread_fresh_lease_is_let_go_of_off_the_loop(unread: Unread) {
            let (_ctx, mut runtime) = idle_runtime();
            let storage = runtime.app.storage.clone();
            let (release, _answer) = asked(&runtime, ReleaseWhen::Now);
            let (mut release, _) = pending(runtime.advance_release(release, None, true));
            landed(&mut release);
            let catalog = hold_catalog(&storage);
            let (release, _) = pending(runtime.advance_release(release, None, true));
            let replacement = replacement(&release);
            catalog.send(()).unwrap();
            reserved(&release);
            let catalog = hold_catalog(&storage);

            let started = Instant::now();
            match unread {
                Unread::Dropped => drop(release),
                Unread::Discarded => release.refuse(UNKNOWN_SESSION.into()),
                Unread::LoopExited => drop(vec![release]),
            }
            let ended_within = started.elapsed();
            let _ = catalog.send(());

            assert!(ended_within < LET_GO_PROMPTLY, "{BLOCKED_ON_LET_GO}");
            assert!(freed(&storage, replacement), "{LEASE_KEPT}");
            runtime.handles.cancel();
        }
    }

    mod vacate {
        use std::iter;
        use std::mem;
        use std::path::PathBuf;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use caudra_agent::PromptAdmission;
        use caudra_agent::session::SessionEvent;
        use caudra_agent::session::control::{
            AgentCommand, ControlError, ControlReply, Departed, Leave, LeaveOrder, QueueItem,
            QueuedMessage, SessionCommand,
        };
        use caudra_agent::worktree::CLOSING_WITHIN;
        use caudra_storage::sessions::{SessionDatabase, SessionLease};
        use crossterm::event::Event;
        use flume::{Receiver, Sender, TryRecvError};
        use futures_lite::future;
        use smol::Timer;

        use super::super::super::config_reload::tests::tab_roots_only;
        use super::super::super::tests::{
            NO_BACKGROUND, TRANSITION_NOT_HELD, drive_while, idle_runtime_with_background,
            idle_runtime_with_context, quiet_event_loop, undrawn_terminal,
        };
        use super::super::super::{SessionRuntime, SpawnCtx};
        use super::super::{
            MOVED_OUT, VACATE_ONLY_TAB, VACATE_SAVE_TIMED_OUT, VACATED, vacate_tabs,
        };
        use super::release::pause;
        use crate::agent::ModelSlot;
        use crate::app::mode::Mode;
        use crate::app::tests::{btw_reply, gated_provider};
        use crate::test_host::{runtime_queue, runtime_tasks};

        const ROOT: &str = "/projects/removed";
        const WAIT: Duration = Duration::from_secs(5);
        const NOT_STORED: &str = "the save of a session leaving its worktree never landed";
        const PROMPTED: &str = "Keep going in the worktree";
        const UNANSWERED: &str = "the tab's runtime never answered the controller";
        const NOT_AGREED: &str = "a stored session leaving its worktree must agree";
        const NOT_CLOSED: &str = "a tab told to go must close";
        const NOT_FREED: &str = "a closed tab's lease must be free once the removal hears it left";
        const NOT_KEPT: &str = "a tab that moved keeps its session's lease";
        const NOT_ADMITTED: &str = "the tab never admitted a background task";
        const MOVE_OUT_STALLED: &str =
            "a tab moving out must not wait on the loop for its background tasks";
        const KEY_TAKEN_WHILE_MOVING_OUT: &str = "a key pressed while a tab moves out waits";
        const KEY_UNTAKEN_ONCE_MOVED: &str = "a key held while a tab moved out is taken";
        const NO_BOUNDARY: &str = "a tab that moved never opened its boundary";
        const AGREED_EARLY: &str = "a tab leaving its worktree agreed before its save landed";
        const RUNTIME_STARTS_NOT_HELD: &str = "a tab's runtime must hold the runs it starts on its own while the tab may leave, and let them go once it stays";
        const RESERVATION_KEPT: &str = "a tab that moved out still holds its background tasks";
        const PICKED: &str = "picked before the hold";
        const NOT_PICKED: &str = "the session never started the run it picked";
        const PICKED_RUN_NOT_REFUSED: &str = "a tab whose session picked a run it has not heard of yet must refuse the removal as busy and keep taking runs";
        const PICKED_RUN_NOT_FINISHED: &str =
            "a run picked before the hold must finish in the session that refused the removal";
        const IDLE_CLAIM_REFUSED: &str = "an idle tab must not refuse a removal because its runtime holds the dispatch lock for a claim that picks no run";
        const UNCHECKED: &str =
            "a tab's runtime never answered whether it picked a run as the tab held its runs";
        const NOT_LEAVING: &str = "an idle tab asked to leave its worktree must start leaving";
        const LOCKED_PAST_DEADLINE_NOT_BUSY: &str = "a tab whose runtime holds the dispatch lock past the removal's deadline must refuse it as busy and stay";
        /// About as long as a commit took under disk load, past the two
        /// seconds tabs leaving a worktree once allowed.
        const SLOW_SAVE: Duration = Duration::from_secs(4);

        type Agreed = Receiver<Result<(), ControlError>>;

        /// The tabs `ctx` runs, the first asked to leave `ROOT` for a removal
        /// with the second focused, once the first's save has landed.
        fn leaving(tabs: usize) -> (Vec<SessionRuntime>, SpawnCtx, LeaveOrder, Agreed) {
            leaving_for(tabs, None)
        }

        /// [`leaving`], the first moving to its counterpart under
        /// `destination` once told to go.
        fn leaving_for(
            tabs: usize,
            destination: Option<PathBuf>,
        ) -> (Vec<SessionRuntime>, SpawnCtx, LeaveOrder, Agreed) {
            let (first, ctx) = idle_runtime_with_context();
            let mut sessions = vec![first];
            while sessions.len() < tabs {
                let session = &sessions[0].app.state.session;
                sessions.push(ctx.spawn_fresh_runtime(session, None).unwrap());
            }
            let (order, leave) = Leave::pair();
            let (reply, agreed) = ControlReply::channel();
            let deadline = Instant::now() + CLOSING_WITHIN;
            sessions[0].vacate(PathBuf::from(ROOT), destination, deadline, leave, reply);
            vacate_landed(&mut sessions[0]);
            (sessions, ctx, order, agreed)
        }

        /// Waits until the save `runtime` started to leave is stored, and its runtime answered
        /// whether it picked a run as the tab held its runs, keeping both for the tab to read.
        fn vacate_landed(runtime: &mut SessionRuntime) {
            let vacating = runtime.vacating.as_mut().expect(NOT_STORED);
            assert!(vacating.landed(WAIT), "{NOT_STORED}");
        }

        fn stop(sessions: Vec<SessionRuntime>) {
            for runtime in sessions {
                runtime.handles.cancel();
            }
        }

        /// Runs [`vacate_tabs`] again once each tab moving out is held still, which it is off
        /// the loop.
        fn vacate_once_held(
            sessions: &mut Vec<SessionRuntime>,
            focused: &mut usize,
            ctx: &SpawnCtx,
        ) {
            for runtime in sessions.iter_mut() {
                runtime.wait_held(WAIT);
            }
            let _ = vacate_tabs(sessions, focused, ctx);
        }

        /// A tab asked at `asked_at` to leave `ROOT` by the deadline a
        /// removal gives, its save held until the sender sends.
        fn held_vacate(
            runtime: &mut SessionRuntime,
            ctx: &SpawnCtx,
            asked_at: Instant,
        ) -> (LeaveOrder, Agreed, Sender<()>) {
            let resume = pause(&ctx.storage_writer);
            let (order, leave) = Leave::pair();
            let (reply, agreed) = ControlReply::channel();
            let deadline = asked_at + CLOSING_WITHIN;
            runtime.vacate(PathBuf::from(ROOT), None, deadline, leave, reply);
            let vacating = runtime.vacating.as_mut().expect(NOT_LEAVING);
            assert!(vacating.checked(WAIT), "{UNCHECKED}");
            (order, agreed, resume)
        }

        /// The save of a tab leaving for a removal is waited for as long as
        /// the removal waits, so one the disk holds up for seconds agrees.
        #[test]
        fn a_save_held_up_for_seconds_agrees_within_the_deadline() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let asked_at = Instant::now();
            let (_order, agreed, resume) = held_vacate(&mut runtime, &ctx, asked_at);

            assert!(
                runtime
                    .settled_vacate(false, asked_at + SLOW_SAVE)
                    .is_none()
            );
            assert!(agreed.is_empty(), "{AGREED_EARLY}");
            resume.send(()).unwrap();
            vacate_landed(&mut runtime);
            assert!(
                runtime
                    .settled_vacate(false, asked_at + SLOW_SAVE)
                    .is_none()
            );

            assert!(matches!(agreed.try_recv(), Ok(Ok(()))), "{NOT_AGREED}");
            assert!(runtime.app.being_removed);
            assert!(runtime.handles.vacating(), "{RUNTIME_STARTS_NOT_HELD}");
            runtime.handles.cancel();
        }

        /// A save still under way at the removal's deadline refuses, so the
        /// tab stays and takes prompts again.
        #[test]
        fn a_save_outlasting_the_deadline_refuses_the_removal() {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let asked_at = Instant::now();
            let (_order, agreed, resume) = held_vacate(&mut runtime, &ctx, asked_at);

            let departing = runtime.settled_vacate(false, asked_at + CLOSING_WITHIN);

            assert!(departing.is_none());
            assert!(matches!(
                agreed.try_recv(),
                Ok(Err(ControlError::Failed(reason))) if reason == VACATE_SAVE_TIMED_OUT
            ));
            assert!(runtime.vacating.is_none());
            assert!(!runtime.app.being_removed);
            assert!(!runtime.handles.vacating(), "{RUNTIME_STARTS_NOT_HELD}");
            resume.send(()).unwrap();
            runtime.handles.cancel();
        }

        /// A run the session picks after the tab found it idle and before the hold refuses the
        /// removal as busy without holding them, and the session goes on to finish it.
        #[test]
        fn a_run_picked_since_the_tab_found_its_session_idle_refuses_the_removal() {
            let (mut runtime, mut ctx) = idle_runtime_with_context();
            let (provider, script) = gated_provider();
            runtime.handles.model_slot.store(Arc::new(ModelSlot {
                model: runtime.app.state.model.clone(),
                provider,
                home: None,
            }));
            runtime.app.state.mode = Mode::Build;
            runtime.app.state.applied_mode = Mode::Build;
            ctx.config.generate_titles = false;
            runtime.open_session(&ctx).unwrap();
            let input = runtime.app.build_agent_input(&QueuedMessage {
                text: PICKED.into(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            });
            let (queue, run_id) = (runtime_queue(&runtime.handles), runtime.app.run_id);
            queue
                .push(QueueItem::prepared(
                    input,
                    run_id,
                    PromptAdmission::Queue,
                    None,
                ))
                .unwrap();
            script.requests.recv_timeout(WAIT).expect(NOT_PICKED);
            let (_order, leave) = Leave::pair();
            let (reply, answered) = ControlReply::channel();

            runtime.hold_for_vacate(
                PathBuf::from(ROOT),
                None,
                Instant::now() + CLOSING_WITHIN,
                leave,
                reply,
            );
            if runtime.vacating.is_some() {
                vacate_landed(&mut runtime);
                let _ = runtime.settled_vacate(false, Instant::now());
            }
            let refused = answered.try_recv();
            let held = runtime.handles.vacating();
            script.responses.send(btw_reply(PICKED)).unwrap();

            assert!(
                matches!(refused, Ok(Err(ControlError::Busy { .. }))),
                "{PICKED_RUN_NOT_REFUSED}: {refused:?}"
            );
            assert!(runtime.vacating.is_none(), "{PICKED_RUN_NOT_REFUSED}");
            assert!(!held, "{RUNTIME_STARTS_NOT_HELD}");
            assert!(
                queue.sender().run_finished().recv_timeout(WAIT).is_ok(),
                "{PICKED_RUN_NOT_FINISHED}"
            );
            runtime.handles.cancel();
        }

        /// An idle tab asked to leave while its runtime holds the dispatch lock for a claim that
        /// picks no run holds its runs and starts leaving, and agrees once the runtime lets go.
        #[test]
        fn an_idle_tab_leaves_while_its_runtime_claims_nothing_under_the_dispatch_lock() {
            let (mut runtime, _ctx) = idle_runtime_with_context();
            let queue = runtime.handles.queue.clone();
            let claiming = queue.sender().lock_dispatch();
            let (_order, leave) = Leave::pair();
            let (reply, agreed) = ControlReply::channel();
            let deadline = Instant::now() + CLOSING_WITHIN;

            runtime.vacate(PathBuf::from(ROOT), None, deadline, leave, reply);
            let answered = agreed.try_recv();
            let held = runtime.handles.vacating();
            drop(claiming);
            vacate_landed(&mut runtime);
            let departing = runtime.settled_vacate(false, Instant::now());

            assert!(
                matches!(answered, Err(TryRecvError::Empty)),
                "{IDLE_CLAIM_REFUSED}: {answered:?}"
            );
            assert!(held, "{RUNTIME_STARTS_NOT_HELD}");
            assert!(departing.is_none());
            assert!(matches!(agreed.try_recv(), Ok(Ok(()))), "{NOT_AGREED}");
            runtime.handles.cancel();
        }

        /// A tab whose runtime still holds the dispatch lock at the removal's deadline cannot
        /// tell whether it picked a run there, so it refuses as busy and lets its runs go.
        #[test]
        fn a_dispatch_lock_held_past_the_deadline_refuses_the_removal_as_busy() {
            let (mut runtime, _ctx) = idle_runtime_with_context();
            let queue = runtime.handles.queue.clone();
            let claiming = queue.sender().lock_dispatch();
            let (_order, leave) = Leave::pair();
            let (reply, answered) = ControlReply::channel();
            let deadline = Instant::now() + CLOSING_WITHIN;
            runtime.vacate(PathBuf::from(ROOT), None, deadline, leave, reply);

            let departing = runtime.settled_vacate(false, deadline);
            let held = runtime.handles.vacating();
            drop(claiming);

            assert!(departing.is_none());
            let answered = answered.try_recv();
            assert!(
                matches!(answered, Ok(Err(ControlError::Busy { .. }))),
                "{LOCKED_PAST_DEADLINE_NOT_BUSY}: {answered:?}"
            );
            assert!(
                runtime.vacating.is_none(),
                "{LOCKED_PAST_DEADLINE_NOT_BUSY}"
            );
            assert!(!runtime.app.being_removed);
            assert!(!held, "{RUNTIME_STARTS_NOT_HELD}");
            runtime.handles.cancel();
        }

        /// A tab that agreed to leave closes once told to go, the tab in
        /// front saying so, and the removal hears it left once its lease is
        /// free.
        #[test]
        fn a_tab_told_to_go_closes_and_frees_its_lease() {
            let (mut sessions, ctx, order, agreed) = leaving(2);
            let id = sessions[0].id();
            let mut focused = 1;

            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            let agreed = agreed.try_recv();
            let gone = order.go();
            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            vacate_once_held(&mut sessions, &mut focused, &ctx);
            let gone = smol::block_on(gone);

            assert!(matches!(agreed, Ok(Ok(()))), "{NOT_AGREED}");
            assert!(gone.is_ok(), "{gone:?}");
            assert_eq!(sessions.len(), 1, "{NOT_CLOSED}");
            assert_eq!(focused, 0);
            assert_ne!(sessions[0].id(), id);
            let notice = sessions[0].app.main_chat().last_message_text().to_owned();
            assert!(notice.starts_with(VACATED), "{notice}");
            assert!(
                SessionLease::acquire(&ctx.storage, id).is_ok(),
                "{NOT_FREED}"
            );
            stop(sessions);
        }

        /// A tab that agreed to leave stays, taking prompts again, once the
        /// removal drops its order untold.
        #[test]
        fn a_tab_whose_removal_went_no_further_stays_and_takes_prompts() {
            let (mut sessions, ctx, order, agreed) = leaving(2);
            let mut focused = 1;

            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            drop(order);
            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);

            assert!(matches!(agreed.try_recv(), Ok(Ok(()))), "{NOT_AGREED}");
            assert_eq!(sessions.len(), 2);
            assert!(sessions[0].vacating.is_none());
            assert_eq!(sessions[0].app.check_run_admission(), Ok(()));
            stop(sessions);
        }

        /// What the runtime of the tab answers `command`, sent straight to it as a controller
        /// the runtime serves sends it.
        fn runtime_answer(
            runtime: &SessionRuntime,
            command: impl FnOnce(ControlReply<()>) -> SessionCommand,
        ) -> Result<(), ControlError> {
            let (reply, answer) = ControlReply::channel();
            runtime.handles.forward(command(reply));
            answer.recv_timeout(WAIT).expect(UNANSWERED)
        }

        fn sent_prompt(
            runtime: &SessionRuntime,
        ) -> impl FnOnce(ControlReply<()>) -> SessionCommand {
            let input = runtime.app.build_agent_input(&QueuedMessage {
                text: PROMPTED.into(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            });
            move |reply| SessionCommand::SendInput {
                input: Box::new(input),
                reply,
            }
        }

        fn retried(reply: ControlReply<()>) -> SessionCommand {
            SessionCommand::Run {
                command: AgentCommand::RetryNow,
                reply,
            }
        }

        /// A prompt or other work that reaches the runtime of a tab leaving for a removal, as
        /// an ACP client's does, is refused as being removed and queues nothing, and work is
        /// taken again once the tab stays.
        #[test]
        fn an_acp_prompt_to_a_tab_leaving_for_a_removal_is_refused() {
            let (mut sessions, ctx, order, _agreed) = leaving(2);
            let mut focused = 1;
            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);

            let prompted = runtime_answer(&sessions[0], sent_prompt(&sessions[0]));
            let retried_leaving = runtime_answer(&sessions[0], retried);
            let queued = sessions[0].handles.queue.entries().len();
            drop(order);
            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            let retried_staying = runtime_answer(&sessions[0], retried);

            assert!(
                matches!(prompted, Err(ControlError::BeingRemoved)),
                "{prompted:?}"
            );
            assert!(
                matches!(retried_leaving, Err(ControlError::BeingRemoved)),
                "{retried_leaving:?}"
            );
            assert_eq!(queued, 0);
            assert!(retried_staying.is_ok(), "{retried_staying:?}");
            stop(sessions);
        }

        /// The only tab, with no main checkout to move to, refuses to leave,
        /// since the terminal would be left in a directory about to be
        /// deleted, and takes prompts again.
        #[test]
        fn the_only_tab_refuses_to_leave() {
            let (mut sessions, ctx, _order, agreed) = leaving(1);
            let mut focused = 0;

            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);

            assert!(
                matches!(agreed.try_recv(), Ok(Err(ControlError::Failed(refusal))) if refusal == VACATE_ONLY_TAB)
            );
            assert_eq!(sessions.len(), 1);
            assert!(sessions[0].vacating.is_none());
            assert_eq!(sessions[0].app.check_run_admission(), Ok(()));
            stop(sessions);
        }

        /// A tab moving out alone holds its own background tasks still for the move, and
        /// lets them go once it moved.
        #[test]
        fn a_tab_running_background_tasks_moves_out_alone() {
            let (mut runtime, ctx) = idle_runtime_with_background();
            let destination = tempfile::tempdir().unwrap();
            let cwd = destination.path().to_path_buf();

            let saved = runtime.move_out(cwd.clone(), &ctx).unwrap();

            assert!(
                matches!(saved.recv_timeout(WAIT), Ok(Ok(()))),
                "{NOT_STORED}"
            );
            assert_eq!(runtime.app.state.session.cwd, cwd.to_string_lossy());
            let background = runtime_tasks(&runtime.handles).expect(NO_BACKGROUND);
            assert!(background.suspend().is_ok(), "{RESERVATION_KEPT}");
            runtime.handles.cancel();
        }

        /// A tab moving out refuses, staying where it was, while another workspace
        /// transition holds its background tasks.
        #[test]
        fn a_tab_moving_out_refuses_while_a_workspace_transition_holds_it() {
            let (mut runtime, ctx) = idle_runtime_with_background();
            let background = runtime_tasks(&runtime.handles).expect(NO_BACKGROUND);
            let held = background.suspend().unwrap();
            let refusal = background.suspend().err().expect(TRANSITION_NOT_HELD);
            let tab = runtime.app.state.session.cwd.clone();
            let destination = tempfile::tempdir().unwrap();

            let moved = runtime.move_out(destination.path().to_path_buf(), &ctx);

            assert!(
                matches!(&moved, Err(ControlError::Failed(reason)) if *reason == refusal),
                "{moved:?}"
            );
            assert_eq!(runtime.app.state.session.cwd, tab);
            drop(held);
            runtime.handles.cancel();
        }

        /// The only tab told to go moves in place to the main checkout and
        /// keeps its session and lease, the removal hearing where once the
        /// move is stored. A prompt then runs there.
        #[test]
        fn the_only_tab_told_to_go_moves_to_the_main_checkout() {
            let main = tempfile::tempdir().unwrap();
            let destination = main.path().to_path_buf();
            let (mut sessions, ctx, order, agreed) = leaving_for(1, Some(destination.clone()));
            let id = sessions[0].id();
            let mut focused = 0;

            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            let agreed = agreed.try_recv();
            let gone = order.go();
            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            vacate_once_held(&mut sessions, &mut focused, &ctx);
            let gone = smol::block_on(gone);

            assert!(matches!(agreed, Ok(Ok(()))), "{NOT_AGREED}");
            assert!(
                matches!(&gone, Ok(Departed::Moved(cwd)) if *cwd == destination),
                "{gone:?}"
            );
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].id(), id);
            assert!(sessions[0].vacating.is_none());
            assert_eq!(
                sessions[0].app.state.session.cwd,
                destination.to_string_lossy()
            );
            assert_eq!(
                SessionDatabase::open_state(&ctx.storage)
                    .unwrap()
                    .local_session_cwd(id)
                    .unwrap(),
                Some(destination.to_string_lossy().into_owned())
            );
            assert_eq!(sessions[0].app.check_run_admission(), Ok(()));
            let notice = sessions[0].app.main_chat().last_message_text().to_owned();
            assert!(notice.starts_with(MOVED_OUT), "{notice}");
            assert!(
                SessionLease::acquire(&ctx.storage, id).is_err(),
                "{NOT_KEPT}"
            );
            stop(sessions);
        }

        /// A tab told to go holds its background tasks still off the loop: while a task
        /// admission holds them, the loop paints and holds the keys pressed, then the tab
        /// moves and the loop takes them.
        #[test]
        fn a_tab_moving_out_never_waits_on_the_loop_for_its_background_tasks() {
            let (runtime, ctx) = idle_runtime_with_background();
            let background = runtime_tasks(&runtime.handles).expect(NO_BACKGROUND);
            let main = tempfile::tempdir().unwrap();
            let destination = main.path().to_path_buf();
            let tab = PathBuf::from(&runtime.app.state.session.cwd);
            let mut sessions = vec![runtime];
            let (order, leave) = Leave::pair();
            let (reply, _agreed) = ControlReply::channel();
            let deadline = Instant::now() + CLOSING_WITHIN;
            sessions[0].vacate(
                PathBuf::from(ROOT),
                Some(destination.clone()),
                deadline,
                leave,
                reply,
            );
            vacate_landed(&mut sessions[0]);
            let mut focused = 0;
            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            let gone = order.go();
            let admitted = smol::block_on(background.admission()).expect(NOT_ADMITTED);
            let mut terminal = undrawn_terminal();
            let mut event_loop =
                quiet_event_loop(&mut terminal, sessions, ctx, tab_roots_only(&tab));

            let _ = event_loop.advance_vacates();
            let waiting = event_loop.sessions[0]
                .moving_out
                .as_ref()
                .is_some_and(|moving| moving.reserved.is_empty());
            event_loop.paint().unwrap();
            event_loop.input.feed(Event::FocusGained);
            while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
                event_loop.handle_wake(wake).unwrap();
            }
            let held = event_loop.input.receiver().len();
            drop(admitted);

            assert!(waiting, "{MOVE_OUT_STALLED}");
            assert_eq!(held, 1, "{KEY_TAKEN_WHILE_MOVING_OUT}");
            vacate_once_held(
                &mut event_loop.sessions,
                &mut event_loop.focused,
                &event_loop.ctx,
            );
            let gone = smol::block_on(gone);
            assert!(
                matches!(&gone, Ok(Departed::Moved(cwd)) if *cwd == destination),
                "{gone:?}"
            );
            drive_while(&mut event_loop, |event_loop| {
                !event_loop.input.receiver().is_empty()
            });
            assert!(
                event_loop.input.receiver().is_empty(),
                "{KEY_UNTAKEN_ONCE_MOVED}"
            );
            stop(mem::take(&mut event_loop.sessions));
        }

        /// A tab's move opens one boundary, which names where it moved, so
        /// a host showing the tab tells its clients once.
        #[test]
        fn a_tab_told_to_go_names_where_it_moved_at_one_boundary() {
            let main = tempfile::tempdir().unwrap();
            let destination = main.path().to_path_buf();
            let (mut sessions, ctx, order, _agreed) = leaving_for(1, Some(destination.clone()));
            let watcher = sessions[0].handles.events.subscribe();
            let mut focused = 0;

            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            let gone = order.go();
            let _ = vacate_tabs(&mut sessions, &mut focused, &ctx);
            vacate_once_held(&mut sessions, &mut focused, &ctx);
            let gone = smol::block_on(gone);
            let boundary = smol::block_on(future::or(
                async {
                    loop {
                        if let SessionEvent::Boundary(snapshot) =
                            watcher.recv_event_async().await.expect(NO_BOUNDARY)
                        {
                            return snapshot;
                        }
                    }
                },
                async {
                    Timer::after(WAIT).await;
                    panic!("{NO_BOUNDARY}");
                },
            ));

            assert!(matches!(gone, Ok(Departed::Moved(_))), "{gone:?}");
            assert_eq!(boundary.cwd, Some(destination));
            assert!(
                iter::from_fn(|| watcher.try_recv_event().ok())
                    .all(|event| !matches!(event, SessionEvent::Boundary(_)))
            );
            stop(sessions);
        }
    }

    /// A tab saves for a take-over, a removal, or a move through whoever writes its session:
    /// a write of the tab's own would collide with the record its runtime wrote.
    mod saved_by_the_writer {
        use std::path::PathBuf;
        use std::time::{Duration, Instant, SystemTime};

        use caudra_agent::peers::{ReleaseRequest, ReleaseWhen};
        use caudra_agent::session::control::{ControlReply, Leave};
        use caudra_agent::worktree::CLOSING_WITHIN;
        use caudra_storage::sessions::SessionError;
        use test_case::test_case;

        use super::super::super::tests::idle_runtime_with_context;
        use super::super::super::{SessionRuntime, SpawnCtx};
        use super::super::{Release, ReleaseProgress, Stage};
        use crate::load_app_session;

        const DRAFT: &str = "a draft whoever writes the session keeps";
        const ROOT: &str = "/projects/removed";
        const WAIT: Duration = Duration::from_secs(5);
        const NOT_ANSWERED: &str = "the save never answered";
        const NOT_SAVING: &str = "the tab started no save";

        type Stored = Result<(), SessionError>;

        fn released(runtime: &mut SessionRuntime, _ctx: &SpawnCtx) -> Stored {
            let (request, _answer) =
                ReleaseRequest::new(runtime.id(), ReleaseWhen::Idle, SystemTime::now() + WAIT);
            let ReleaseProgress::Pending(release, _) =
                runtime.advance_release(Release::new(request), None, false)
            else {
                panic!("{NOT_SAVING}");
            };
            let Stage::Saving(saving) = release.stage else {
                panic!("{NOT_SAVING}");
            };
            saving.done.recv_timeout(WAIT).expect(NOT_ANSWERED)
        }

        fn vacated(runtime: &mut SessionRuntime, _ctx: &SpawnCtx) -> Stored {
            let (_order, leave) = Leave::pair();
            let (reply, _agreed) = ControlReply::channel();
            let deadline = Instant::now() + CLOSING_WITHIN;
            runtime.vacate(PathBuf::from(ROOT), None, deadline, leave, reply);
            let vacating = runtime.vacating.as_ref().expect(NOT_SAVING);
            vacating
                .saving
                .save
                .done
                .recv_timeout(WAIT)
                .expect(NOT_ANSWERED)
        }

        fn moved_out(runtime: &mut SessionRuntime, ctx: &SpawnCtx) -> Stored {
            let destination = tempfile::tempdir().unwrap();
            let saved = runtime
                .move_out(destination.path().to_path_buf(), ctx)
                .unwrap();
            saved.recv_timeout(WAIT).expect(NOT_ANSWERED)
        }

        #[test_case(released; "release_runtime_writes")]
        #[test_case(vacated; "vacate_runtime_writes")]
        #[test_case(moved_out; "move_out_runtime_writes")]
        fn a_tab_saves_through_whoever_writes_its_session(
            save: fn(&mut SessionRuntime, &SpawnCtx) -> Stored,
        ) {
            let (mut runtime, ctx) = idle_runtime_with_context();
            runtime.app.input_box.set_input(DRAFT.into());

            let stored = save(&mut runtime, &ctx);

            assert!(stored.is_ok(), "{stored:?}");
            let record = load_app_session(runtime.id(), &ctx.storage).unwrap();
            assert_eq!(record.meta.input_draft.as_deref(), Some(DRAFT));
            runtime.handles.cancel();
        }
    }

    #[cfg(unix)]
    mod registration {
        use std::fs::Permissions;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;

        use caudra_agent::peers::PeerHost;
        use caudra_config::{Feature, FeatureFlags};

        use super::super::super::tests::idle_runtime_configured;

        const PEER_DIRECTORY_MODE: u32 = 0o700;
        const UNREGISTERED: &str = "a local tab's session must register with the TUI's messaging";

        #[test]
        fn a_local_tab_registers_its_session_with_the_tuis_peer_host() {
            let directory = tempfile::Builder::new()
                .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let host =
                Arc::new(PeerHost::start_in(directory.path().into(), Arc::default()).unwrap());

            let (runtime, _ctx) = idle_runtime_configured(|ctx| {
                ctx.config.features = FeatureFlags::NONE.with(Feature::AgentMessaging);
                ctx.peer_host = Some(Arc::clone(&host));
            });

            let registration = runtime.handles.peer().current().expect(UNREGISTERED);
            assert_eq!(registration.session_id(), runtime.id());
            runtime.handles.cancel();
        }
    }
}
