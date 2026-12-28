use std::collections::{HashMap, HashSet};
use std::mem;
#[cfg(test)]
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::AgentEvent;
use caudra_agent::agent::aside::{
    AsideChange, AsideEnd, AsideEvent, AsideOutcome, AsideQuestion, AsideStep, AsideStepKind,
    ConversationMark, SUGGEST_HEADER, Suggestion, catch_up_question,
};
#[cfg(test)]
use caudra_agent::agent::aside::{AsideThread, message_text};
#[cfg(test)]
pub(super) use caudra_agent::agent::aside::{CATCHUP_FOCUS_PREFIX, CATCHUP_HEADER, CATCHUP_PROMPT};
use caudra_agent::context::{ContextKey, RequestPrefix};
use caudra_agent::session::control::{
    AsideAdmission, AsideAsk, AsidePrompt, AsideRefusal, AsideRequest, ControlError, ControlReply,
    Controller, SessionCommand,
};
use caudra_agent::session::query::{BoundPrefix, SessionQuery};
use caudra_providers::{CacheKey, ImageSource, format_tokens};
use caudra_storage::id::SessionRef;
use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};

use crate::chat::Chat;
use crate::components::command::{ASIDE_CATCHUP, ASIDE_NEW, ASIDE_SUMMARIZE, CommandAction};
use crate::components::input::{InputBox, InputState, Submission, image_chip_label};
use crate::components::keybindings::key;
use crate::components::paste_editor::PasteEditorTarget;
use crate::components::side_transcript::{
    BtwOrigin, BtwResult, MOVED_ON_NOTE, SideAction, SideFooter, SideTranscript,
};
use crate::components::status_bar::context_share;
use crate::components::tooltip::Tip;
use crate::components::{DisplayMessage, DisplayRole, Overlay, counted};
use crate::image::try_parse_image_path;
use crate::inline_image::ImageRef;
use crate::input_document::{InputDraft, PasteId};
use crate::repaint::{Cadence, Dirty};

use super::image_paste::ImageLoad;
use super::{App, COPIED_SELECTION, HISTORY_UNREADABLE, PermissionRouting};

const TITLE: &str = " /btw · Side conversation ";
const CLARIFICATION_TITLE: &str = " /btw · Clarify questions ";
const CHAT_NAME: &str = "/btw";
/// What the permission prompt says asked, for a call a side question made.
pub(super) const PERMISSION_ORIGIN: &str = "/btw";
const STOPPED_NOTE: &str = "Stopped.";
/// Heads a question another controller of the session asked.
pub(crate) const ASKED_FROM_PREFIX: &str = "Asked from ";
pub(super) const NOT_IN_BTW: &str = " does not run in /btw";
pub(super) const STILL_ANSWERING: &str = "/btw is still answering. Send this once it finishes.";
pub(super) const BACKGROUND_ANSWERED: &str = "/btw answered in the background";
pub(super) const BACKGROUND_FAILED: &str = "/btw stopped in the background without an answer";
const REOPEN_PREFIX: &str = ". Press ";
const REOPEN_SUFFIX: &str = " in its chat to read it";
pub(super) const RUN_LOST: &str = "The side question stopped without an answer";
pub(super) const PROMPT_INITIALIZING: &str = "System prompt is still initializing";
pub(super) const TASK_HISTORY_UNAVAILABLE: &str =
    "This task's conversation is not loaded, so /btw cannot read it";
/// Drawn where the thread's snapshot of the conversation ends, so the reader
/// can tell what the side question could and could not see.
pub(crate) const BTW_CUTOFF_MARKER: &str = "/btw reads the conversation up to here";
/// The window's pinned header: what the window is, then where it forks.
pub(super) const HEADER_INTRO: &str =
    "Side conversation · read-only tools · nothing here enters the conversation it reads";
const HEADER_SEPARATOR: &str = " · ";
pub(super) const MAIN_SOURCE: &str = "main";
pub(super) const TASK_SOURCE_PREFIX: &str = "task ";
pub(super) const PENDING_PREFIX: &str = "Forks ";
pub(super) const PENDING_SUFFIX: &str = " when you send";
pub(super) const FORKED_PREFIX: &str = "Forked from ";
pub(super) const MOVED_ON_SUFFIX: &str = " has moved on since";

pub(super) const NOTHING_TO_CATCH_UP: &str = "Nothing to catch up on yet";
pub(super) const NOTHING_TO_SUMMARIZE: &str =
    "Nothing to summarize yet. Ask a question first, then wait for its answer";
pub(super) const NO_SUGGESTION: &str =
    "The answer did not match the form, so it cannot fill it. Copy it instead.";
pub(super) const UNSUGGESTABLE: &str = "/btw cannot suggest answers to this form";
pub(super) const FORM_GONE: &str = "The question form is gone, so there is nothing to fill";
pub(super) const NOTHING_FILLED: &str = "The suggestion changed no answer on the form";
pub(super) const FILLED_PREFIX: &str = "Filled ";
pub(super) const FILLED_SUFFIX: &str = " on the form, unsubmitted";
pub(super) const ANSWER_NOUN: &str = "answer";
/// Between a draft the composer already held and a summary put after it.
pub(super) const DRAFT_SEPARATOR: &str = "\n\n";

/// How often a run nobody is watching is drained.
pub(super) const BACKGROUND_POLL: Duration = Duration::from_millis(250);
/// Where a side thread forks: the conversation it reads, how full that
/// conversation's window is, and the model the thread asks.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ForkPoint {
    source: String,
    context: Option<(u32, u32)>,
    model: String,
}

pub(super) enum ForkState {
    /// No question sent yet: the thread reads the conversation when one is.
    Pending,
    Forked,
    /// The conversation grew past what the thread read.
    MovedOn,
}

/// The rows pinned above a side thread.
pub(super) fn fork_header(fork: &ForkPoint, state: ForkState) -> Vec<String> {
    let source = &fork.source;
    let mut where_from = match state {
        ForkState::Pending => format!("{PENDING_PREFIX}{source}{PENDING_SUFFIX}"),
        ForkState::Forked | ForkState::MovedOn => format!("{FORKED_PREFIX}{source}"),
    };
    if let Some((used, window)) = fork.context {
        where_from.push_str(&format!(
            "{HEADER_SEPARATOR}{}/{} ({}%)",
            format_tokens(u64::from(used)),
            format_tokens(u64::from(window)),
            context_share(used, window)
        ));
    }
    where_from.push_str(&format!("{HEADER_SEPARATOR}{}", fork.model));
    if matches!(state, ForkState::MovedOn) {
        where_from.push_str(&format!("{HEADER_SEPARATOR}{source}{MOVED_ON_SUFFIX}"));
    }
    vec![HEADER_INTRO.to_owned(), where_from]
}

/// The side conversation the window shows, and where it forked as its base
/// was read. The session's runtime keeps its messages. Closing the window
/// keeps it until it is cleared or the session changes.
pub(crate) struct BtwThread {
    /// What attached clients know the thread by, once the runtime said.
    id: Option<u64>,
    /// How far the conversation had got when the thread last read it.
    mark: Option<ConversationMark>,
    fork: ForkPoint,
    /// The transcript already says the conversation moved on past it.
    moved_on: bool,
}

impl BtwThread {
    fn new(id: Option<u64>, mark: Option<ConversationMark>, fork: ForkPoint) -> Self {
        Self {
            id,
            mark,
            fork,
            moved_on: false,
        }
    }

    fn rebase(&mut self, mark: Option<ConversationMark>, fork: ForkPoint) {
        self.mark = mark;
        self.fork = fork;
        self.moved_on = false;
    }

    /// Whether the conversation, as `mark` finds it, is still what the
    /// thread read.
    fn reads(&self, mark: ConversationMark) -> bool {
        self.mark.is_none_or(|read| read == mark)
    }
}

/// The thread the session's runtime keeps for the window shown, as a test
/// reads it.
#[cfg(test)]
pub(crate) struct ThreadView {
    pub(crate) id: u64,
    thread: AsideThread,
}

#[cfg(test)]
impl ThreadView {
    /// The text of every message the next question extends.
    pub(super) fn base_texts(&self) -> Vec<String> {
        self.messages().iter().filter_map(message_text).collect()
    }

    /// The model the thread asks and the cache it reads.
    pub(super) fn route(&self) -> (String, Option<&CacheKey>) {
        let prefix = self.prefix();
        (prefix.model.spec(), prefix.cache_key.as_ref())
    }
}

#[cfg(test)]
impl Deref for ThreadView {
    type Target = AsideThread;

    fn deref(&self) -> &AsideThread {
        &self.thread
    }
}

/// A side question's window, the conversation it asks about, and the thread
/// it keeps once the first question is sent.
pub(crate) struct SideQuestion {
    /// The task whose conversation it reads, `None` for the main one.
    task: Option<String>,
    window: SideTranscript,
    thread: Option<BtwThread>,
    /// The question form a clarification is about, as the window last showed
    /// it. Only a clarification has one.
    context: Option<String>,
}

impl SideQuestion {
    fn new(task: Option<String>, mut window: SideTranscript) -> Self {
        window.open();
        Self {
            task,
            window,
            thread: None,
            context: None,
        }
    }

    /// Says once under the last answer that the conversation moved on since.
    fn note_moved_on(&mut self) {
        if let Some(thread) = self.thread.as_mut()
            && !thread.moved_on
        {
            thread.moved_on = true;
            self.window.push_notice(MOVED_ON_NOTE);
        }
    }
}

/// The side question a run answers: a clarification, which is only ever
/// shown, or the thread a conversation keeps, shown or closed.
#[derive(Clone, PartialEq, Eq)]
struct RunOwner {
    task: Option<String>,
    clarifying: bool,
}

impl RunOwner {
    fn of(side: &SideQuestion) -> Self {
        Self {
            task: side.task.clone(),
            clarifying: side.context.is_some(),
        }
    }
}

/// The side question the session's runtime is answering. Closing the window
/// of a thread does not stop it: the run goes on and settles into the thread
/// its conversation keeps.
struct AsideRun {
    id: u64,
    owner: RunOwner,
    /// What this screen asked it for, whose window already shows where it
    /// forked. `None` for a run another front end asked.
    asked: Option<Purpose>,
    /// The approvals it waits on, which go with it.
    approvals: HashSet<String>,
}

impl AsideRun {
    fn track_approval(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::PermissionRequest(request) => {
                self.approvals.insert(request.id.clone());
            }
            AgentEvent::PermissionRequestResolved { request_id, .. } => {
                self.approvals.remove(request_id);
            }
            _ => {}
        }
    }
}

/// What the runtime reported of side questions while this screen waited to hear of its own.
enum HeldAside {
    Event(AsideEvent),
    Step(AsideStep),
}

/// What a question this screen asks is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Question,
    CatchUp,
    /// The summary that fits where `/btw` was opened, which its window then
    /// offers to use.
    Summary(BtwOrigin),
}

/// A question this screen asked the runtime, to show once the runtime took it.
struct Asking {
    header: String,
    images: Arc<[ImageSource]>,
    owner: RunOwner,
    purpose: Purpose,
    unasked: Unasked,
}

/// What a question the runtime did not take puts back.
struct Unasked {
    /// The line the composer sent, with what it attached.
    draft: Option<InputState>,
    /// The window was opened for this question, so it goes with it.
    fresh_window: bool,
}

/// Every side question: the one shown, or the clarification kept behind its
/// form, and the ones closed and kept per conversation. The session's
/// runtime answers them and reports on the session's stream.
#[derive(Default)]
pub(crate) struct Btw {
    side: Option<SideQuestion>,
    parked: HashMap<Option<String>, SideQuestion>,
    run: Option<AsideRun>,
    /// While the runtime has yet to say whether it took this screen's question, what it reports
    /// of side questions, kept for once it has: its own run's start may come first.
    admitting: Option<Vec<HeldAside>>,
    /// Pictures still loading, each for the side question it was pasted into.
    images: Vec<(RunOwner, ImageLoad)>,
    /// The runtime a test asks on, and what it reports.
    #[cfg(test)]
    pub(crate) harness: Option<Arc<crate::test_host::AsideHarness>>,
}

impl Btw {
    pub(crate) fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// The side question `owner` names, shown or kept.
    fn owner_mut(&mut self, owner: &RunOwner) -> Option<&mut SideQuestion> {
        match self.side.as_mut() {
            Some(side) if RunOwner::of(side) == *owner => Some(side),
            _ if owner.clarifying => None,
            _ => self.parked.get_mut(&owner.task),
        }
    }

    /// The side question the live run answers.
    fn run_side_mut(&mut self) -> Option<&mut SideQuestion> {
        let owner = self.run.as_ref()?.owner.clone();
        self.owner_mut(&owner)
    }

    /// The live run, if the runtime knows it by `aside_id`.
    fn live(&self, aside_id: u64) -> bool {
        self.run.as_ref().is_some_and(|run| run.id == aside_id)
    }

    /// Whether the live run answers the side question shown.
    fn runs_shown(&self) -> bool {
        self.run.as_ref().is_some_and(|run| {
            self.side
                .as_ref()
                .is_some_and(|side| RunOwner::of(side) == run.owner)
        })
    }

    fn awaits_approval(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| !run.approvals.is_empty())
    }

    pub(crate) fn is_clarifying(&self) -> bool {
        self.side
            .as_ref()
            .is_some_and(|side| side.context.is_some())
    }

    pub(crate) fn text_input_active(&self) -> bool {
        self.side
            .as_ref()
            .is_some_and(|side| side.window.text_input_active())
    }

    pub(crate) fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        self.is_open()
            && self
                .side
                .as_mut()
                .is_some_and(|side| side.window.handle_text(text, paste))
    }

    pub(crate) fn contains(&self, pos: Position) -> bool {
        self.is_open()
            && self
                .side
                .as_ref()
                .is_some_and(|side| side.window.contains(pos))
    }

    pub(crate) fn scroll_at(&mut self, at: Position, delta: i32) {
        if let Some(side) = self.side.as_mut() {
            side.window.scroll_at(at, delta);
        }
    }

    pub(crate) fn view(&mut self, frame: &mut Frame, area: Rect, ghost: Option<&str>) -> Rect {
        self.side
            .as_mut()
            .map_or_else(Rect::default, |side| side.window.view(frame, area, ghost))
    }

    /// The composer keys type into: the shown window's while it takes text,
    /// `fallback` otherwise.
    pub(super) fn composer_or<'a>(&'a mut self, fallback: &'a mut InputBox) -> &'a mut InputBox {
        match self
            .side
            .as_mut()
            .filter(|side| side.window.text_input_active())
        {
            Some(side) => side.window.composer_mut(),
            None => fallback,
        }
    }

    /// The shown window's composer, while it takes text.
    pub(super) fn composer(&self) -> Option<&InputBox> {
        self.window()?.composer()
    }

    /// Every composer a thread keeps, shown or closed, so each resolves
    /// mentions and commits as the session's own does.
    pub(super) fn composers_mut(&mut self) -> impl Iterator<Item = &mut InputBox> {
        self.side
            .iter_mut()
            .chain(self.parked.values_mut())
            .map(|side| side.window.composer_mut())
    }

    fn handle_key(&mut self, key: KeyEvent) -> SideAction {
        self.side
            .as_mut()
            .map_or(SideAction::Ignored, |side| side.window.handle_key(key))
    }

    fn handle_mouse(&mut self, event: MouseEvent, cwd: &Path) -> SideAction {
        self.side.as_mut().map_or(SideAction::Ignored, |side| {
            side.window.handle_mouse(event, cwd)
        })
    }

    /// The thread the runtime keeps for the window shown, once it asked.
    #[cfg(test)]
    pub(crate) fn thread(&self) -> Option<ThreadView> {
        let side = self.side.as_ref()?;
        side.thread.as_ref()?;
        let (id, thread) = self
            .harness
            .as_ref()?
            .thread(side.task.as_deref(), side.context.is_some())?;
        Some(ThreadView { id, thread })
    }

    pub(crate) fn window(&self) -> Option<&SideTranscript> {
        self.side.as_ref().map(|side| &side.window)
    }

    fn window_mut(&mut self) -> Option<&mut SideTranscript> {
        self.side.as_mut().map(|side| &mut side.window)
    }

    #[cfg(test)]
    pub(crate) fn has_parked(&self) -> bool {
        !self.parked.is_empty()
    }

    /// Every thread the windows keep, as the runtime keys them.
    fn keys(&self) -> impl Iterator<Item = RunOwner> + '_ {
        self.side
            .iter()
            .chain(self.parked.values())
            .map(RunOwner::of)
    }
}

impl Overlay for Btw {
    fn is_open(&self) -> bool {
        self.side.as_ref().is_some_and(|side| side.window.is_open())
    }

    /// Hides the window. What closing means for the thread it shows, the app
    /// settles on its next tick.
    fn close(&mut self) {
        if let Some(side) = self.side.as_mut() {
            side.window.close();
        }
    }

    /// A run whose window is closed still reports, so the app keeps
    /// reading it.
    fn cadence(&self) -> Cadence {
        Cadence::any([
            self.side
                .as_ref()
                .map_or(Cadence::IDLE, |side| side.window.cadence()),
            Cadence::when(
                self.run.is_some() && !self.runs_shown(),
                Cadence::polling(BACKGROUND_POLL),
            ),
        ])
    }

    fn tooltip(&self) -> Option<Tip> {
        self.side.as_ref()?.window.tooltip()
    }
}

/// `text`, asked with what `submission` attached.
fn aside_question(submission: &Submission, text: String) -> AsideQuestion {
    AsideQuestion {
        text,
        images: submission.images.clone(),
        mentions: submission.mentions.clone(),
        commits: submission.commits.clone(),
    }
}

/// What the status bar says when a run ends behind a closed window.
pub(super) fn background_flash(outcome: &str) -> String {
    format!(
        "{outcome}{REOPEN_PREFIX}{}{REOPEN_SUFFIX}",
        key::ASK_BTW.label
    )
}

/// Why the session's runtime did not take a question this screen asked.
fn refusal(admission: Result<AsideAdmission, ControlError>) -> String {
    match admission {
        Ok(AsideAdmission::Unready) => PROMPT_INITIALIZING.to_owned(),
        Ok(AsideAdmission::Busy) => STILL_ANSWERING.to_owned(),
        Ok(AsideAdmission::Refused(refusal)) => match refusal {
            AsideRefusal::NoConversation => TASK_HISTORY_UNAVAILABLE.to_owned(),
            AsideRefusal::Unreadable(error) => format!("{HISTORY_UNREADABLE}{error}"),
            AsideRefusal::NothingToCatchUp => NOTHING_TO_CATCH_UP.to_owned(),
        },
        Ok(AsideAdmission::Started { .. }) => RUN_LOST.to_owned(),
        Err(error) => error.to_string(),
    }
}

impl App {
    fn btw_window(&self, title: &'static str, footer: SideFooter) -> SideTranscript {
        let chat = Chat::new(
            CHAT_NAME.to_owned(),
            Path::new(&self.state.session.cwd),
            self.ui_config.clone(),
            self.lua_event_handle.clone(),
        );
        SideTranscript::new(title, footer, chat).with_composer(self.input_box.aside())
    }

    pub(super) fn open_question_btw(&mut self) {
        if !self.question_form.is_open() {
            return;
        }
        let asker = self.question_asker();
        self.follow_session(SessionQuery::RequestPrefix(asker.as_deref().map(Arc::from)));
        if self.btw_prompt_for(asker.as_deref()).is_none() {
            self.flash(PROMPT_INITIALIZING.into());
            return;
        }
        self.close_extract();
        if !self.btw.is_clarifying() {
            self.close_btw();
        }
        self.autoscroll = None;
        self.selection_state = None;
        let context = self.question_form.clarification_context();
        if self.btw.side.is_none() {
            let mut window = self.btw_window(CLARIFICATION_TITLE, SideFooter::Clarify);
            window.set_origin(BtwOrigin::Question);
            self.btw.side = Some(SideQuestion::new(asker, window));
        }
        let Some(side) = self.btw.side.as_mut() else {
            return;
        };
        if side.context.as_ref() != Some(&context) {
            side.window.push_notice(context.clone());
            side.context = Some(context);
        }
        side.window.open();
        let _ = self.refresh_btw_header();
    }

    /// `F2`: the thread this conversation kept, or an empty `/btw` that reads
    /// the conversation only once the first question is sent, so the answer
    /// sees everything up to then.
    pub(super) fn open_btw_prompt(&mut self) {
        let task = self.active_subagent_id().map(str::to_owned);
        self.follow_session(SessionQuery::RequestPrefix(task.as_deref().map(Arc::from)));
        if self.btw_prompt_for(task.as_deref()).is_none() {
            self.flash(PROMPT_INITIALIZING.into());
            return;
        }
        self.close_extract();
        self.close_btw();
        self.autoscroll = None;
        self.selection_state = None;
        match self.resume_btw(task.clone()) {
            Ok(true) => {}
            Ok(false) => {
                let window = self.btw_window(TITLE, SideFooter::Ask);
                self.btw.side = Some(SideQuestion::new(task, window));
            }
            Err(error) => self.status_bar.flash(error),
        }
        if let Some(window) = self.btw.window_mut() {
            window.set_origin(BtwOrigin::Chat);
        }
        let _ = self.refresh_btw_header();
    }

    /// `F2` on the plan waiting for approval: the conversation's own thread,
    /// whose summary is revisions to the plan.
    pub(super) fn open_plan_btw(&mut self) {
        self.open_btw_prompt();
        if let Some(side) = self.btw.side.as_mut() {
            side.window.set_origin(BtwOrigin::Plan);
        }
    }

    pub(super) fn discard_question_btw(&mut self) {
        if self.btw.is_clarifying() {
            self.close_btw();
        }
    }

    /// Takes the side question off the screen. A side thread is kept for its
    /// conversation, and its answer goes on streaming into it, unless it
    /// waits on an approval nobody would see. A clarification is not kept,
    /// so its run stops and the runtime forgets it.
    pub(super) fn close_btw(&mut self) {
        if self.btw.runs_shown() && (self.btw.is_clarifying() || self.btw.awaits_approval()) {
            self.stop_btw_run();
        }
        self.close_btw_dropdowns();
        let Some(mut side) = self.btw.side.take() else {
            return;
        };
        side.window.close();
        self.unmark_btw_cutoff(side.task.as_deref());
        match side.context {
            None => {
                self.btw.parked.insert(side.task.clone(), side);
            }
            Some(_) => self.forget_btw_thread(RunOwner::of(&side)),
        }
    }

    /// Tells the session's runtime to drop the thread `owner` names, which
    /// stops its run if one is answering.
    fn forget_btw_thread(&self, owner: RunOwner) {
        if let Some(runtime) = &self.session_runtime {
            let (reply, _) = ControlReply::channel();
            let forget = SessionCommand::Aside(AsideRequest::Forget {
                task_id: owner.task,
                clarifying: owner.clarifying,
                reply,
            });
            let _ = runtime.request(forget.into());
        }
    }

    /// The window closed itself. A clarification stays behind its form,
    /// stopped; anything else is closed.
    fn btw_closed(&mut self) {
        match self.btw.is_clarifying() {
            true if self.btw.runs_shown() => self.stop_btw_run(),
            true => {}
            false => self.close_btw(),
        }
    }

    /// The popups over the composer take the keys they have a use for, as
    /// they do over the session's own composer: the `@` and `#` popups, then
    /// the slash palette. The window takes the rest. The paste chord attaches
    /// the picture on the clipboard.
    pub(super) fn handle_btw_key(&mut self, key: KeyEvent) {
        if key::PASTE.matches(key) && self.btw.text_input_active() {
            return self.paste_btw_clipboard_image();
        }
        let mention = self.mention_popup.handle_key(key);
        if self.handle_mention_action(mention).is_some() {
            return;
        }
        let commit = self.commit_popup.handle_key(key);
        if self.handle_commit_action(commit).is_some() {
            return;
        }
        match self.btw_palette.handle_key(key) {
            CommandAction::Passthrough => {
                let action = self.btw.handle_key(key);
                self.handle_btw_action(action);
                self.sync_btw_dropdowns();
            }
            action => self.handle_btw_palette_action(action),
        }
    }

    /// Typed or pasted text, which the popups then follow.
    pub(super) fn handle_btw_text(&mut self, text: &str, paste: bool) -> bool {
        let taken = self.btw.handle_text(text, paste);
        self.sync_btw_dropdowns();
        taken
    }

    /// A paste into `/btw`, which attaches the pictures it names, or the one
    /// on the clipboard when it is empty, as the session's composer does.
    pub(super) fn paste_into_btw(&mut self, text: &str) {
        if text.is_empty() {
            return self.paste_btw_clipboard_image();
        }
        let pictures: Vec<_> = text.lines().filter_map(try_parse_image_path).collect();
        if pictures.is_empty() {
            self.handle_btw_text(text, true);
            return;
        }
        for (path, media_type) in pictures {
            if let Some(load) = self.load_file_image(path, media_type) {
                self.queue_btw_image(load);
            }
        }
    }

    fn paste_btw_clipboard_image(&mut self) {
        if self.btw.images.is_empty()
            && let Some(load) = self.load_clipboard_image()
        {
            self.queue_btw_image(load);
        }
    }

    fn queue_btw_image(&mut self, load: ImageLoad) {
        if let Some(side) = &self.btw.side {
            self.btw.images.push((RunOwner::of(side), load));
        }
    }

    /// Attaches each picture that finished loading to the side question it
    /// was pasted into, shown or kept. One whose thread is gone is dropped.
    fn poll_btw_images(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        let mut index = 0;
        while index < self.btw.images.len() {
            let Ok(result) = self.btw.images[index].1.try_recv() else {
                index += 1;
                continue;
            };
            let (owner, _) = self.btw.images.swap_remove(index);
            dirty = Dirty::YES;
            if let Some(image) = self.landed_image(result)
                && let Some(side) = self.btw.owner_mut(&owner)
            {
                side.window.composer_mut().attach_image(image);
            }
        }
        dirty
    }

    /// Follows the composer's line with the slash palette, and its caret
    /// with the `@` and `#` popups. A clarification has no palette: its line
    /// is about the form.
    pub(super) fn sync_btw_dropdowns(&mut self) {
        self.sync_btw_palette();
        self.sync_mention_popups();
    }

    pub(super) fn sync_btw_palette(&mut self) {
        let line = self
            .btw
            .side
            .as_ref()
            .filter(|side| side.context.is_none())
            .and_then(|side| side.window.composer())
            .map(|composer| (composer.palette_text(), composer.buffer.palette_caret()));
        match line {
            Some((line, caret)) => {
                let _ = self.btw_palette.sync(&line, caret, false);
            }
            None => self.btw_palette.close(),
        }
    }

    fn close_btw_dropdowns(&mut self) {
        self.btw_palette.close();
        self.mention_popup.close();
        self.commit_popup.close();
    }

    /// A command the palette ran goes in as the window's Enter would send
    /// it, so a line sent while an answer streams waits behind it.
    fn handle_btw_palette_action(&mut self, action: CommandAction) {
        let Some(window) = self.btw.window_mut() else {
            return;
        };
        match action {
            CommandAction::Consumed | CommandAction::Passthrough => return,
            CommandAction::Complete(completion) => window.composer_mut().complete(&completion),
            CommandAction::Run(completion) => {
                window.composer_mut().complete(&completion);
                let action = window.handle_key(KeyEvent::from(KeyCode::Enter));
                self.handle_btw_action(action);
            }
            CommandAction::Usage(usage) => return self.flash(usage),
        }
        self.sync_btw_dropdowns();
    }

    /// The window, and the popups over its composer.
    pub(super) fn view_btw(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        let ghost = self.btw_palette.ghost();
        let rect = self.btw.view(frame, area, ghost.as_deref());
        if let Some(composer) = self.btw.window().and_then(SideTranscript::composer_area) {
            if self.btw_palette.is_active() {
                self.btw_palette.view(frame, composer);
            }
            self.mention_popup.view(frame, composer);
            self.commit_popup.view(frame, composer);
        }
        rect
    }

    /// Runs a command typed in the `/btw` composer, or asks the line. A
    /// command that acts on the session says it does not run here. What the
    /// composer attached goes with whatever is asked, and back into it with
    /// the line when nothing is.
    fn submit_btw(&mut self, submission: Submission) {
        let line = submission.text.clone();
        let unsent = InputState::new(submission.draft.clone(), submission.images.clone());
        if line.trim() == ASIDE_SUMMARIZE {
            return self.summarize_typed(unsent);
        }
        if self.btw.is_clarifying() || !line.starts_with('/') {
            let question = aside_question(&submission, line.clone());
            return self.continue_btw(line, question, Some(unsent));
        }
        let command = self.btw_palette.parse(&line);
        match command.name.as_str() {
            ASIDE_NEW => self.clear_btw_thread(),
            ASIDE_CATCHUP => {
                let (header, text) = catch_up_question(command.args.trim());
                let question = aside_question(&submission, text);
                let origin = self.btw.window().map(SideTranscript::origin);
                self.open_btw(
                    self.active_subagent_id().map(str::to_owned),
                    header,
                    question,
                    Purpose::CatchUp,
                    origin.unwrap_or_default(),
                    Some(unsent),
                );
            }
            name => {
                if let Some(custom) = self.btw_palette.find_custom_command(name) {
                    match self.render_command(custom, &command.args) {
                        Ok(text) => {
                            let question = aside_question(&submission, text);
                            self.continue_btw(line, question, Some(unsent));
                        }
                        Err(refusal) => {
                            self.flash(refusal.to_string());
                            self.restore_btw_draft(unsent);
                        }
                    }
                } else if self.command_palette.resolve(name).is_some() {
                    self.flash(format!("{name}{NOT_IN_BTW}"));
                    self.restore_btw_draft(unsent);
                } else {
                    let question = aside_question(&submission, line.clone());
                    self.continue_btw(line, question, Some(unsent));
                }
            }
        }
    }

    /// Opens the long paste the composer folded, to edit it in place.
    fn open_btw_paste_editor(&mut self, id: PasteId) {
        if let Some(text) = self
            .btw
            .composer()
            .and_then(|composer| composer.paste_text(id))
        {
            let text = text.to_owned();
            self.paste_editor.open(PasteEditorTarget::Btw, id, text);
        }
    }

    fn open_btw_image(&mut self, index: usize) {
        let image = self
            .btw
            .composer()
            .and_then(|composer| composer.pending_images().get(index))
            .and_then(|source| ImageRef::from_source(source, &image_chip_label(index)));
        if let Some(image) = image {
            self.open_image_viewer(image);
        }
    }

    /// Whether the pointer was the window's or the popups' over its composer.
    pub(super) fn handle_btw_mouse(&mut self, event: MouseEvent) -> bool {
        let mention = self.mention_popup.handle_mouse(event);
        if self.handle_mention_action(mention).is_some() {
            return true;
        }
        let commit = self.commit_popup.handle_mouse(event);
        if self.handle_commit_action(commit).is_some() {
            return true;
        }
        match self.btw_palette.handle_mouse(event) {
            CommandAction::Passthrough => {}
            action => {
                self.handle_btw_palette_action(action);
                return true;
            }
        }
        let cwd = self.state.session.cwd.clone();
        let action = self.btw.handle_mouse(event, Path::new(&cwd));
        let ignored = action == SideAction::Ignored;
        self.handle_btw_action(action);
        !ignored
    }

    /// An outside click hides the window as Esc would.
    pub(super) fn dismiss_btw(&mut self) {
        Overlay::close(&mut self.btw);
        self.btw_closed();
    }

    fn handle_btw_action(&mut self, action: SideAction) {
        match action {
            SideAction::Ignored | SideAction::Consumed => {}
            SideAction::Close => self.btw_closed(),
            SideAction::Copy(text) => self.copy_to_clipboard(&text),
            SideAction::CopySelection(text) => self.copy_labelled(&text, COPIED_SELECTION),
            SideAction::Submit(submission) => self.submit_btw(submission),
            SideAction::EditPaste(id) => self.open_btw_paste_editor(id),
            SideAction::OpenImage(index) => self.open_btw_image(index),
            SideAction::Clear => self.clear_btw_thread(),
            SideAction::Interrupt => self.stop_btw_run(),
            SideAction::Summarize(origin) => self.summarize_btw(origin),
            SideAction::Use(result) => self.use_btw_result(result),
        }
    }

    /// `/summarize` typed in the composer, which asks what the summary
    /// control would, or puts the line back and says why it cannot.
    fn summarize_typed(&mut self, unsent: InputState) {
        match self.btw.window().map(SideTranscript::summarize) {
            Some(SideAction::Summarize(origin)) => self.summarize_btw(origin),
            _ => {
                self.flash(NOTHING_TO_SUMMARIZE.into());
                self.restore_btw_draft(unsent);
            }
        }
    }

    /// Asks the shown thread for the summary `origin` takes: a message for
    /// the main chat, revisions to the plan, or answers to the form.
    fn summarize_btw(&mut self, origin: BtwOrigin) {
        let ask = match origin {
            BtwOrigin::Chat => AsideAsk::summary(),
            BtwOrigin::Plan => AsideAsk::refine_plan(),
            BtwOrigin::Question => AsideAsk::from(SUGGEST_HEADER),
        };
        let unasked = Unasked {
            draft: None,
            fresh_window: false,
        };
        self.ask_btw(ask.header, ask.question, Purpose::Summary(origin), unasked);
    }

    /// Puts a summary where `/btw` was opened. Nothing is sent or submitted.
    fn use_btw_result(&mut self, result: BtwResult) {
        match result {
            BtwResult::Message(text) => self.hand_btw_to_composer(&text),
            BtwResult::Plan(text) => {
                if self.plan_form.is_visible() {
                    self.plan_form.hide();
                    self.arm_autopilot_stop();
                }
                self.hand_btw_to_composer(&text);
            }
            BtwResult::Suggestion(suggestion) => self.apply_btw_suggestion(&suggestion),
        }
    }

    fn hand_btw_to_composer(&mut self, text: &str) {
        self.close_btw();
        let buffer = &mut self.input_box.buffer;
        buffer.move_to_end();
        if !buffer.display_text().trim_end().is_empty() {
            buffer.insert_text(DRAFT_SEPARATOR);
        }
        buffer.insert_text(text);
    }

    /// Fills the form with `suggestion` and goes back to it.
    fn apply_btw_suggestion(&mut self, suggestion: &Suggestion) {
        if !self.question_form.is_open() {
            return self.flash(FORM_GONE.into());
        }
        let filled = self.question_form.apply_suggestion(suggestion);
        self.discard_question_btw();
        self.flash(match filled {
            0 => NOTHING_FILLED.to_owned(),
            filled => format!(
                "{FILLED_PREFIX}{}{FILLED_SUFFIX}",
                counted(filled, ANSWER_NOUN)
            ),
        });
    }

    /// `Ctrl+L`: forgets the thread the window shows and leaves an empty
    /// `/btw` in its place.
    pub(super) fn clear_btw_thread(&mut self) {
        let task = match &self.btw.side {
            Some(side) => side.task.clone(),
            None => self.active_subagent_id().map(str::to_owned),
        };
        let cleared = RunOwner {
            task: task.clone(),
            clarifying: false,
        };
        if self
            .btw
            .run
            .as_ref()
            .is_some_and(|run| run.owner == cleared)
        {
            self.stop_btw_run();
        }
        self.forget_btw_thread(cleared);
        self.close_btw_dropdowns();
        let origin = self.btw.window().map(SideTranscript::origin);
        if let Some(side) = self.btw.side.take() {
            self.unmark_btw_cutoff(side.task.as_deref());
        }
        self.btw.parked.remove(&task);
        let mut window = self.btw_window(TITLE, SideFooter::Ask);
        window.set_origin(origin.unwrap_or_default());
        self.btw.side = Some(SideQuestion::new(task, window));
        let _ = self.refresh_btw_header();
    }

    /// Forgets every side question, for a session that is going away, and
    /// has the session's runtime forget their threads too, so a session the
    /// same runtime goes on with asks its next one afresh.
    pub(super) fn discard_btw_threads(&mut self) {
        self.stop_btw_run();
        let kept: Vec<RunOwner> = self.btw.keys().collect();
        for owner in kept {
            self.forget_btw_thread(owner);
        }
        if let Some(side) = self.btw.side.take() {
            self.unmark_btw_cutoff(side.task.as_deref());
        }
        self.btw = Btw {
            #[cfg(test)]
            harness: self.btw.harness.take(),
            ..Btw::default()
        };
    }

    /// Reopens what `task`'s conversation kept, if it kept anything. A
    /// thread whose conversation has moved on says so and gets no transcript
    /// marker until its next question catches it up. One whose conversation
    /// can no longer be read stays kept, and the reason is the error.
    fn resume_btw(&mut self, task: Option<String>) -> Result<bool, String> {
        let Some(mut side) = self.btw.parked.remove(&task) else {
            return Ok(false);
        };
        let current = match &side.thread {
            None => true,
            Some(thread) => match self.btw_mark(task.as_deref()) {
                Ok(mark) => thread.reads(mark),
                Err(error) => {
                    self.btw.parked.insert(task, side);
                    return Err(error);
                }
            },
        };
        side.window.open();
        if side.thread.is_some() && !current {
            side.note_moved_on();
        }
        let marked = side.thread.is_some() && current;
        self.btw.side = Some(side);
        if marked {
            self.mark_btw_cutoff(task.as_deref());
        }
        Ok(true)
    }

    /// The task whose question the form shows, `None` for the main agent's.
    fn question_asker(&self) -> Option<String> {
        if self.question_form.deferred_task().is_some() {
            return None;
        }
        self.question_subagent.clone().or_else(|| {
            self.task_interactions
                .question
                .as_ref()
                .map(|origin| origin.task_id.clone())
        })
    }

    /// The prefix a side question over `task` would send, which the window
    /// shows before its first question, once the session's runtime can run
    /// one. A task this process ran continues its own prefix. One restored
    /// from an earlier process has none, so it borrows the main session's.
    fn btw_prompt_for(&self, task: Option<&str>) -> Option<Arc<RequestPrefix>> {
        self.session_runtime.as_ref()?;
        match self.session_prefix(task)? {
            BoundPrefix::Task(prefix) => Some(prefix),
            BoundPrefix::Main { prompt, .. } => (!prompt.system.is_empty()).then(|| {
                Arc::new(prompt.prefix(CacheKey::session(&SessionRef::from(self.state.session.id))))
            }),
        }
    }

    /// The model a side question over `task` would ask, as far as the window
    /// knows before the runtime says.
    fn btw_model(&self, task: Option<&str>) -> String {
        self.btw_prompt_for(task)
            .map(|prefix| prefix.model.id.clone())
            .unwrap_or_default()
    }

    /// How far the conversation a side question over `task` reads has got:
    /// an open task's as it commits, then a finished one's as it was kept.
    fn btw_mark(&self, task: Option<&str>) -> Result<ConversationMark, String> {
        let Some(task) = task else {
            return Ok(match &self.shared_history {
                Some(history) => ConversationMark::live(&history.load()),
                None => ConversationMark::kept(0),
            });
        };
        if let Some(mirror) = self
            .context_store
            .as_ref()
            .and_then(|store| store.live_history(&ContextKey::task(task)))
        {
            return Ok(ConversationMark::live(&mirror.load()));
        }
        self.session_subagent_history()
            .and_then(|snapshot| {
                snapshot
                    .records()
                    .get(task)
                    .map(|record| ConversationMark::kept(record.messages().len()))
            })
            .ok_or_else(|| TASK_HISTORY_UNAVAILABLE.to_owned())
    }

    /// Where a thread over `task` forks, read as the status bar reads that
    /// conversation now, asking `model`.
    fn btw_fork_point(&self, task: Option<&str>, model: String) -> ForkPoint {
        let (source, context) = match task {
            None => {
                let model = self.status_main_model();
                let snapshot = self.main_context_snapshot();
                let context =
                    self.context_usage(&self.chats[0], model.as_deref(), snapshot.as_deref());
                (MAIN_SOURCE.to_owned(), Some(context))
            }
            Some(task) => match self.chat_for_task(task) {
                Some(index) => {
                    let chat = &self.chats[index];
                    let context = self.context_usage(chat, None, None);
                    (format!("{TASK_SOURCE_PREFIX}{}", chat.name), Some(context))
                }
                None => (format!("{TASK_SOURCE_PREFIX}{task}"), None),
            },
        };
        ForkPoint {
            source,
            context: context.filter(|(_, window)| *window > 0),
            model,
        }
    }

    /// Pins where the shown side question forks. Before its first question
    /// it follows the conversation as it grows; after, it names what the
    /// thread read, and says once the conversation moved past it.
    fn refresh_btw_header(&mut self) -> Dirty {
        let Some(side) = &self.btw.side else {
            return Dirty::NO;
        };
        let task = side.task.as_deref();
        let header = match &side.thread {
            Some(thread) => {
                let moved_on =
                    thread.moved_on || self.btw_mark(task).is_ok_and(|mark| !thread.reads(mark));
                let state = match moved_on {
                    true => ForkState::MovedOn,
                    false => ForkState::Forked,
                };
                fork_header(&thread.fork, state)
            }
            None => match self.btw_prompt_for(task) {
                Some(prefix) => fork_header(
                    &self.btw_fork_point(task, prefix.model.id.clone()),
                    ForkState::Pending,
                ),
                None => vec![HEADER_INTRO.to_owned()],
            },
        };
        self.btw
            .side
            .as_mut()
            .map_or(Dirty::NO, |side| side.window.set_header(header))
    }

    /// The transcript of the conversation `task` names, while it is open.
    fn btw_chat(&mut self, task: Option<&str>) -> Option<&mut Chat> {
        let index = match task {
            None => 0,
            Some(task) => self.chat_for_task(task)?,
        };
        self.chats.get_mut(index)
    }

    /// Streaming text is not in history yet and draws below every message,
    /// so a marker appended now lands exactly where the snapshot cuts.
    fn mark_btw_cutoff(&mut self, task: Option<&str>) {
        if let Some(chat) = self.btw_chat(task) {
            chat.remove_notice(BTW_CUTOFF_MARKER);
            chat.push(DisplayMessage::new(
                DisplayRole::Notice,
                BTW_CUTOFF_MARKER.into(),
            ));
        }
    }

    fn unmark_btw_cutoff(&mut self, task: Option<&str>) {
        if let Some(chat) = self.btw_chat(task) {
            chat.remove_notice(BTW_CUTOFF_MARKER);
        }
    }

    /// `/btw <question>` in the conversation shown. A question this screen
    /// did not get to ask stays in the window's composer.
    pub(crate) fn start_btw(&mut self, question: String) {
        let task = self.active_subagent_id().map(str::to_owned);
        let asked = AsideQuestion::text(question.clone());
        let draft = InputDraft {
            text: question.clone(),
            ..InputDraft::default()
        };
        let unsent = InputState::new(draft, Vec::new());
        self.open_btw(
            task,
            question,
            asked,
            Purpose::Question,
            BtwOrigin::Chat,
            Some(unsent),
        );
    }

    /// A `/btw` with a canned question, headed by a short label rather than
    /// the prompt, so the transcript does not repeat the whole prompt.
    pub(crate) fn start_catchup(&mut self, focus: &str) {
        let (header, question) = catch_up_question(focus);
        self.open_btw(
            self.active_subagent_id().map(str::to_owned),
            header,
            AsideQuestion::text(question),
            Purpose::CatchUp,
            BtwOrigin::Chat,
            None,
        );
    }

    /// Asks `question` in the thread the target conversation kept, or in a
    /// new one, for `purpose`, in a window whose summaries are for `origin`.
    /// When it was not asked, the reason is flashed and `unsent` goes back in
    /// the window.
    fn open_btw(
        &mut self,
        task: Option<String>,
        header: String,
        question: AsideQuestion,
        purpose: Purpose,
        origin: BtwOrigin,
        unsent: Option<InputState>,
    ) {
        let kept = Unasked {
            draft: unsent,
            fresh_window: false,
        };
        if self.btw.admitting.is_some() {
            return self.unasked(STILL_ANSWERING.into(), kept);
        }
        self.close_extract();
        self.close_btw();
        let resumed = match self.resume_btw(task.clone()) {
            Ok(resumed) => resumed,
            Err(error) => return self.unasked(error, kept),
        };
        if resumed && self.btw.runs_shown() {
            return self.unasked(STILL_ANSWERING.into(), kept);
        }
        if !resumed {
            let window = self.btw_window(TITLE, SideFooter::FollowUp);
            self.btw.side = Some(SideQuestion::new(task, window));
        }
        if let Some(window) = self.btw.window_mut() {
            window.set_origin(origin);
        }
        let unasked = Unasked {
            fresh_window: !resumed,
            ..kept
        };
        self.ask_btw(header, question, purpose, unasked);
    }

    /// Says why a question was not asked, and puts back what it took.
    fn unasked(&mut self, reason: String, unasked: Unasked) {
        self.status_bar.flash(reason);
        if unasked.fresh_window {
            self.btw.side = None;
        }
        if let Some(draft) = unasked.draft {
            self.restore_btw_draft(draft);
        }
    }

    /// Puts back what was not asked, in the window that shows the thread.
    fn restore_btw_draft(&mut self, draft: InputState) {
        if let Some(side) = self.btw.side.as_mut() {
            side.window.set_state(draft);
        }
        self.sync_btw_dropdowns();
    }

    /// Asks the next question over the shown window's thread, so it stays
    /// one cached lineage. When it was not asked, the reason is flashed and
    /// `unsent` goes back in the window.
    pub(crate) fn continue_btw(
        &mut self,
        header: String,
        question: AsideQuestion,
        unsent: Option<InputState>,
    ) {
        let unasked = Unasked {
            draft: unsent,
            fresh_window: false,
        };
        self.ask_btw(header, question, Purpose::Question, unasked);
    }

    /// Has the session's runtime answer `question` in the shown window's
    /// thread, caught up with its conversation, or in a new one when the
    /// window has none, and shows it as `header` once the runtime took it. A
    /// clarification asks about the form as it stands. One the runtime did not
    /// take puts back what `unasked` says.
    fn ask_btw(
        &mut self,
        header: String,
        question: AsideQuestion,
        purpose: Purpose,
        unasked: Unasked,
    ) {
        if self.btw.admitting.is_some() {
            return self.unasked(STILL_ANSWERING.into(), unasked);
        }
        if self.session_runtime.is_none() {
            return self.unasked(PROMPT_INITIALIZING.into(), unasked);
        }
        let Some(side) = &self.btw.side else {
            return;
        };
        let owner = RunOwner::of(side);
        let fresh = side.thread.is_none();
        let images: Arc<[ImageSource]> = question.images.clone().into();
        let ask = AsideAsk {
            header: header.clone(),
            question,
        };
        let prompt = match purpose {
            Purpose::Summary(BtwOrigin::Question) => match self.question_form.suggest_form() {
                Some(form) => AsidePrompt::Suggest {
                    context: self.question_form.suggestion_context(),
                    form,
                },
                None => return self.unasked(UNSUGGESTABLE.into(), unasked),
            },
            _ if owner.clarifying => AsidePrompt::Clarify {
                ask,
                context: self.question_form.clarification_context(),
            },
            Purpose::CatchUp => AsidePrompt::CatchUp(ask),
            _ if fresh => AsidePrompt::NewThread(ask),
            _ => AsidePrompt::Question(ask),
        };
        let task_id = owner.task.clone();
        let asking = Asking {
            header,
            images,
            owner,
            purpose,
            unasked,
        };
        self.btw.admitting = Some(Vec::new());
        self.ask_runtime_then(
            |reply| {
                SessionCommand::Aside(AsideRequest::Start {
                    task_id,
                    prompt,
                    controller: None,
                    reply,
                })
            },
            |app, admission| app.aside_admitted(asking, admission),
        );
    }

    /// Shows the question this screen asked once the runtime took it, else
    /// why it did not, then what the runtime reported meanwhile.
    fn aside_admitted(&mut self, asking: Asking, admission: Result<AsideAdmission, ControlError>) {
        let held = self.btw.admitting.take().unwrap_or_default();
        match admission {
            Ok(AsideAdmission::Started { run_id, .. }) => self.aside_asked(run_id, asking),
            refused => self.unasked(refusal(refused), asking.unasked),
        }
        for aside in held {
            match aside {
                HeldAside::Event(event) => self.on_aside_event(event),
                HeldAside::Step(step) => self.on_aside_step(step),
            }
        }
    }

    /// The window of the question this screen asked shows it running as `run_id`.
    fn aside_asked(&mut self, run_id: u64, asking: Asking) {
        let Asking {
            header,
            images,
            owner,
            purpose,
            ..
        } = asking;
        self.renew_question_wait();
        self.settle_stopped_run();
        let task = owner.task.as_deref();
        let mark = self.btw_mark(task).ok();
        let fork = self.btw_fork_point(task, self.btw_model(task));
        let Some(side) = self.btw.owner_mut(&owner) else {
            return;
        };
        let behind = side
            .thread
            .as_ref()
            .map(|thread| !owner.clarifying && mark.is_some_and(|mark| !thread.reads(mark)));
        match behind {
            None => side.thread = Some(BtwThread::new(None, mark, fork)),
            Some(true) => {
                side.note_moved_on();
                if let Some(thread) = side.thread.as_mut() {
                    thread.rebase(mark, fork);
                }
            }
            Some(false) => {}
        }
        if !owner.clarifying {
            side.window.set_footer(SideFooter::FollowUp);
        }
        side.window.chat_mut().show_user_prompt(header, images);
        side.window.begin_run();
        self.btw.run = Some(AsideRun {
            id: run_id,
            owner: owner.clone(),
            asked: Some(purpose),
            approvals: HashSet::new(),
        });
        if behind != Some(false) {
            self.mark_btw_cutoff(owner.task.as_deref());
        }
        let _ = self.refresh_btw_header();
    }

    /// What the session's runtime says of a side question's run.
    pub(super) fn on_aside_event(&mut self, event: AsideEvent) {
        if let Some(held) = self.btw.admitting.as_mut() {
            return held.push(HeldAside::Event(event));
        }
        match event.change {
            AsideChange::Started { question } if !event.clarifying => {
                self.aside_started(
                    event.aside_id,
                    event.thread_id,
                    event.task_id,
                    event.controller,
                    question,
                );
            }
            AsideChange::Ended { end } => self.aside_ended(event.aside_id, end),
            AsideChange::Started { .. } | AsideChange::Update { .. } => {}
        }
    }

    /// A run this screen did not ask opens its thread's window as the
    /// screen's own question would, without moving focus, and says who asked.
    fn aside_started(
        &mut self,
        aside_id: u64,
        thread_id: u64,
        task: Option<String>,
        controller: Option<Controller>,
        question: String,
    ) {
        if self.btw.live(aside_id) {
            return;
        }
        self.settle_stopped_run();
        self.close_extract();
        self.close_btw();
        if !matches!(self.resume_btw(task.clone()), Ok(true)) {
            let window = self.btw_window(TITLE, SideFooter::FollowUp);
            self.btw.side = Some(SideQuestion::new(task.clone(), window));
        }
        let fork = self.btw_fork_point(task.as_deref(), self.btw_model(task.as_deref()));
        let Some(side) = self.btw.side.as_mut() else {
            return;
        };
        let fresh = side
            .thread
            .as_ref()
            .is_none_or(|thread| thread.id != Some(thread_id));
        if fresh {
            side.thread = Some(BtwThread::new(Some(thread_id), None, fork));
        }
        side.window.set_footer(SideFooter::FollowUp);
        if let Some(controller) = &controller {
            side.window
                .push_notice(format!("{ASKED_FROM_PREFIX}{}", controller.label));
        }
        side.window
            .chat_mut()
            .show_user_prompt(question, Arc::default());
        side.window.begin_run();
        self.btw.run = Some(AsideRun {
            id: aside_id,
            owner: RunOwner::of(side),
            asked: None,
            approvals: HashSet::new(),
        });
        if fresh {
            self.mark_btw_cutoff(task.as_deref());
        }
        let _ = self.refresh_btw_header();
    }

    /// Files how the live run ended in the window it answers. One that ended
    /// behind a closed window says so, since nothing on screen shows it.
    fn aside_ended(&mut self, aside_id: u64, end: AsideEnd) {
        if !self.btw.live(aside_id) {
            return;
        }
        let shown = self.btw.runs_shown();
        let Some(mut run) = self.btw.run.take() else {
            return;
        };
        self.withdraw_btw_approvals(&run.owner, mem::take(&mut run.approvals));
        let background = match end.outcome {
            AsideOutcome::Answered => Some(BACKGROUND_ANSWERED),
            AsideOutcome::Failed => Some(BACKGROUND_FAILED),
            AsideOutcome::Cancelled => None,
        };
        if !shown
            && !run.owner.clarifying
            && let Some(outcome) = background
        {
            self.status_bar.flash(background_flash(outcome));
        }
        let Some(side) = self.btw.owner_mut(&run.owner) else {
            return;
        };
        match end.outcome {
            AsideOutcome::Answered => match (run.asked, end.answer, end.suggestion) {
                (Some(Purpose::Summary(BtwOrigin::Question)), _, Some(suggestion)) => {
                    side.window.offer(BtwResult::Suggestion(suggestion));
                }
                (Some(Purpose::Summary(BtwOrigin::Question)), _, None) => {
                    self.status_bar.flash(NO_SUGGESTION.into());
                }
                (Some(Purpose::Summary(BtwOrigin::Chat)), Some(answer), _)
                    if !answer.trim().is_empty() =>
                {
                    side.window.offer(BtwResult::Message(answer));
                }
                (Some(Purpose::Summary(BtwOrigin::Plan)), Some(answer), _)
                    if !answer.trim().is_empty() =>
                {
                    side.window.offer(BtwResult::Plan(answer));
                }
                _ => {}
            },
            AsideOutcome::Failed => {
                let error = end.error.unwrap_or_else(|| RUN_LOST.to_owned());
                side.window
                    .chat_mut()
                    .push(DisplayMessage::new(DisplayRole::Error, error));
            }
            AsideOutcome::Cancelled => {
                side.window.unqueue();
                let chat = side.window.chat_mut();
                chat.flush();
                chat.cancel_in_progress();
                side.window.push_notice(STOPPED_NOTE);
            }
        }
        side.window.finish_run();
        if let Some(question) = side.window.take_queued().filter(|_| shown) {
            self.submit_btw(question);
        }
    }

    /// A step of a run's answer, as only this process's front ends read it.
    pub(super) fn on_aside_step(&mut self, step: AsideStep) {
        if let Some(held) = self.btw.admitting.as_mut() {
            return held.push(HeldAside::Step(step));
        }
        let live = self.btw.live(step.aside_id);
        match step.step {
            AsideStepKind::Opened {
                mark,
                model,
                rebased,
            } if live => self.aside_opened(step.thread_id, mark, model, rebased),
            AsideStepKind::Event(event) => {
                if let AgentEvent::ToolDone(done) = &*event {
                    self.record_tool_call(done);
                }
                self.take_aside_event(live, *event);
            }
            AsideStepKind::Spent {
                usage,
                cost,
                billing,
            } if live => {
                if let Some(side) = self.btw.run_side_mut() {
                    side.window.record_request(usage, cost, billing);
                }
            }
            AsideStepKind::Opened { .. } | AsideStepKind::Spent { .. } => {}
        }
    }

    /// Where the runtime forked the live run's thread. A run this screen did
    /// not ask may have caught its thread up with a conversation that moved
    /// on, which the window then says, as it does for its own questions.
    fn aside_opened(
        &mut self,
        thread_id: u64,
        mark: ConversationMark,
        model: String,
        rebased: bool,
    ) {
        let Some(run) = &self.btw.run else {
            return;
        };
        let owner = run.owner.clone();
        let caught_up = rebased && run.asked.is_none();
        let fork = self.btw_fork_point(owner.task.as_deref(), model.clone());
        let shown = self.btw.runs_shown();
        let Some(side) = self.btw.owner_mut(&owner) else {
            return;
        };
        if caught_up {
            side.note_moved_on();
        }
        let Some(thread) = side.thread.as_mut() else {
            return;
        };
        thread.id = Some(thread_id);
        match caught_up {
            true => thread.rebase(Some(mark), fork),
            false => {
                thread.mark = Some(mark);
                thread.fork.model = model;
            }
        }
        if caught_up && shown {
            self.mark_btw_cutoff(owner.task.as_deref());
        }
        let _ = self.refresh_btw_header();
    }

    /// Draws a step of the live run's answer. Approvals go to the permission
    /// prompt as a task's do, and one a stopped run leaves is taken off it.
    fn take_aside_event(&mut self, live: bool, event: AgentEvent) {
        let Some(run) = self.btw.run.as_mut().filter(|_| live) else {
            if let AgentEvent::PermissionRequestResolved { request_id, .. } = &event {
                self.permission_prompt.resolve_pending(request_id);
            }
            return;
        };
        run.track_approval(&event);
        let Some(side) = self.btw.run_side_mut() else {
            return;
        };
        let result = side.window.handle_event(event);
        if let PermissionRouting::Taken(Some(mark)) =
            self.route_permission(result, || Some(PERMISSION_ORIGIN.to_owned()))
            && let Some(side) = self.btw.run_side_mut()
        {
            mark.apply(side.window.chat_mut());
        }
    }

    /// The side question on the clock: a clarification whose form is gone
    /// goes with it, and a window something else closed is closed properly.
    pub(super) fn tick_btw(&mut self) -> Dirty {
        #[cfg(test)]
        self.deliver_btw_harness();
        if self.btw.is_clarifying() && !self.question_form.is_open() {
            self.discard_question_btw();
            return Dirty::YES;
        }
        let dirty = self.poll_btw_images();
        if self
            .btw
            .side
            .as_ref()
            .is_some_and(|side| !side.window.is_open() && side.context.is_none())
        {
            self.close_btw();
            return Dirty::YES;
        }
        dirty
            | self.refresh_btw_header()
            | self
                .btw
                .side
                .as_mut()
                .map_or(Dirty::NO, |side| side.window.tick())
    }

    /// Draws the live run as stopped, which the runtime already did. The
    /// question queued behind it goes back to the composer unsent.
    fn settle_stopped_run(&mut self) {
        let Some(mut run) = self.btw.run.take() else {
            return;
        };
        self.withdraw_btw_approvals(&run.owner, mem::take(&mut run.approvals));
        let Some(side) = self.btw.owner_mut(&run.owner) else {
            return;
        };
        side.window.unqueue();
        let chat = side.window.chat_mut();
        chat.flush();
        chat.cancel_in_progress();
        side.window.push_notice(STOPPED_NOTE);
        side.window.finish_run();
    }

    /// Stops the live run and says so where it was cut, unless it already
    /// finished, which settles once the runtime says how. Either way the
    /// question queued behind it goes back to the composer unsent.
    pub(super) fn stop_btw_run(&mut self) {
        if let Some(side) = self.btw.run_side_mut() {
            side.window.unqueue();
        }
        let Some(run_id) = self.btw.run.as_ref().map(|run| run.id) else {
            return;
        };
        self.ask_runtime_then(
            |reply| SessionCommand::Aside(AsideRequest::Stop { run_id, reply }),
            move |app, stopped| {
                let running = app.btw.run.as_ref().is_some_and(|run| run.id == run_id);
                if running && !matches!(stopped, Ok(false)) {
                    app.settle_stopped_run();
                }
            },
        );
    }

    /// Takes a run's approvals off the prompt as the run goes. Stopping the
    /// run cancels each call still waiting on one, and the permission
    /// manager drops its request, so none is left for the reader to answer.
    fn withdraw_btw_approvals(&mut self, owner: &RunOwner, approvals: HashSet<String>) {
        for request_id in approvals {
            self.permission_prompt.resolve_pending(&request_id);
            if let Some(side) = self.btw.owner_mut(owner) {
                side.window.chat_mut().approval_settled(&request_id);
            }
        }
    }

    /// Whether the permission prompt draws over the open `/btw` and takes
    /// its input.
    pub(super) fn prompt_over_btw(&self) -> bool {
        self.btw.is_open() && self.permission_prompt_holds_input()
    }
}

#[cfg(test)]
const RUN_DEADLINE: Duration = Duration::from_secs(30);
#[cfg(test)]
const NO_RUN: &str = "a side question must be running";
#[cfg(test)]
const NO_HARNESS: &str = "the app must ask a test's runtime";
#[cfg(test)]
const RUN_HUNG: &str = "the side question never finished";
#[cfg(test)]
const NEVER_ASKED: &str = "the side question never asked for an approval";
#[cfg(test)]
const NEVER_SETTLED: &str = "the side question never let go of its approval";
#[cfg(test)]
const IMAGE_NEVER_LOADED: &str = "a picture pasted into /btw never loaded";

#[cfg(test)]
impl App {
    fn btw_harness(&self) -> Arc<crate::test_host::AsideHarness> {
        self.btw.harness.clone().expect(NO_HARNESS)
    }

    /// Hands the app what the runtime reported so far, as the event loop
    /// does between two frames.
    pub(crate) fn deliver_btw_harness(&mut self) {
        let Some(harness) = self.btw.harness.clone() else {
            return;
        };
        for envelope in harness.take() {
            self.update(crate::app::Msg::Agent(Box::new(envelope)));
        }
    }

    /// Waits for the live run to end, then settles it as a frame would.
    pub(super) fn await_btw_run(&mut self) {
        self.await_btw_reply();
        self.deliver_btw_harness();
    }

    /// Waits for every picture pasted into a side question to load, then
    /// attaches it as the tick would.
    pub(super) fn settle_btw_images(&mut self) {
        for (_, load) in &mut self.btw.images {
            let (sender, landed) = flume::bounded(1);
            let loaded = load.recv_timeout(RUN_DEADLINE).expect(IMAGE_NEVER_LOADED);
            sender.send(loaded).unwrap();
            *load = landed;
        }
        let _ = self.poll_btw_images();
    }

    /// Shows what the runs report until the prompt holds an approval.
    pub(super) fn await_btw_approval(&mut self) {
        let deadline = std::time::Instant::now() + RUN_DEADLINE;
        let harness = self.btw_harness();
        loop {
            self.deliver_btw_harness();
            if self.permission_prompt.is_open() {
                return;
            }
            assert!(harness.await_event(deadline, |_| true), "{NEVER_ASKED}");
        }
    }

    /// Waits for a stopped run's call to let go of the approval `request_id`.
    /// Stopping the run withdraws the approval from every client at once,
    /// naming it as its own source. The call lets go of it on the broker
    /// only once it has unwound, and tells no client again.
    pub(super) fn await_btw_approval_gone(&self, request_id: &str) {
        let deadline = std::time::Instant::now() + RUN_DEADLINE;
        let harness = self.btw_harness();
        let withdrawn = harness.await_event(deadline, |event| {
            matches!(
                event,
                AgentEvent::PermissionRequestResolved {
                    request_id: gone,
                    source_request_id,
                    ..
                } if gone == request_id && source_request_id == request_id
            )
        });
        assert!(
            withdrawn && harness.await_unwound(deadline),
            "{NEVER_SETTLED}"
        );
    }

    /// Waits for the live run to end and leaves its end for the next frame,
    /// as a run that finished between two frames is.
    pub(super) fn await_btw_reply(&mut self) {
        let run_id = self.btw.run.as_ref().expect(NO_RUN).id;
        let deadline = std::time::Instant::now() + RUN_DEADLINE;
        let ended = self.btw_harness().await_event(deadline, |event| {
            matches!(
                event,
                AgentEvent::Aside(aside)
                    if aside.aside_id == run_id && matches!(aside.change, AsideChange::Ended { .. })
            )
        });
        assert!(ended, "{RUN_HUNG}");
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::SubagentHistoryStore;
    use caudra_agent::session::control::{ControlCapabilities, SessionController, SessionRequest};
    use caudra_agent::session::query::{QueryAnswer, Revisioned};
    use caudra_providers::Message;
    use test_case::test_case;

    use super::*;
    use crate::app::tests::test_app;
    use crate::components::test_model;

    const CONTEXT_USED: u32 = 143_500;
    const CONTEXT_WINDOW: u32 = 372_000;
    const TASK: &str = "task-1";
    const TASK_PROMPT: &str = "Map the session store.";
    /// Reading a task's history in changes nothing a save writes, so the runtime
    /// answers at the revision it answered before.
    const UNCHANGED_REVISION: u64 = 4;
    const NOT_ASKED: &str = "the tab never asked its runtime";

    #[test]
    fn a_remote_task_history_read_in_since_the_last_answer_gives_its_mark() {
        let mut app = test_app();
        app.subagent_history = None;
        let (control, requests) = SessionController::channel(ControlCapabilities::all());
        app.session_runtime = Some(Arc::new(control));
        let read_in = Arc::new(vec![Message::user(TASK_PROMPT.into())]);
        let answers = [
            (
                SubagentHistoryStore::default(),
                Err(TASK_HISTORY_UNAVAILABLE.to_owned()),
            ),
            (
                SubagentHistoryStore::seeded(HashMap::from([(TASK.into(), Arc::clone(&read_in))])),
                Ok(ConversationMark::kept(read_in.len())),
            ),
        ];
        for (store, mark) in answers {
            app.follow_session(SessionQuery::SubagentHistory);
            let Ok(SessionRequest::Command(SessionCommand::Query { reply, .. })) =
                requests.try_recv()
            else {
                panic!("{NOT_ASKED}");
            };
            reply.send(Ok(Revisioned {
                revision: UNCHANGED_REVISION,
                value: QueryAnswer::SubagentHistory(store.snapshot()),
            }));
            for landing in app.take_pending_answers() {
                smol::block_on(landing)(&mut app);
            }
            assert_eq!(app.btw_mark(Some(TASK)), mark);
        }
    }

    fn fork(context: Option<(u32, u32)>) -> ForkPoint {
        ForkPoint {
            source: MAIN_SOURCE.to_owned(),
            context,
            model: test_model().id,
        }
    }

    #[test_case(ForkState::Pending, PENDING_PREFIX, false ; "pending")]
    #[test_case(ForkState::Forked, FORKED_PREFIX, false ; "forked")]
    #[test_case(ForkState::MovedOn, FORKED_PREFIX, true ; "moved_on")]
    fn the_header_says_where_the_thread_forks(state: ForkState, opens: &str, moved_on: bool) {
        let header = fork_header(&fork(Some((CONTEXT_USED, CONTEXT_WINDOW))), state);
        assert_eq!(header[0], HEADER_INTRO);
        let row = &header[1];
        assert!(row.starts_with(opens), "{row}");
        for part in [
            format!(
                "{}/{}",
                format_tokens(u64::from(CONTEXT_USED)),
                format_tokens(u64::from(CONTEXT_WINDOW))
            ),
            format!("({}%)", context_share(CONTEXT_USED, CONTEXT_WINDOW)),
            test_model().id,
        ] {
            assert!(row.contains(&part), "{row} must name {part}");
        }
        assert_eq!(row.ends_with(MOVED_ON_SUFFIX), moved_on, "{row}");
    }

    #[test]
    fn an_unmeasured_conversation_leaves_the_context_out() {
        let header = fork_header(&fork(None), ForkState::Forked);
        assert_eq!(
            header[1],
            format!(
                "{FORKED_PREFIX}{MAIN_SOURCE}{HEADER_SEPARATOR}{}",
                test_model().id
            )
        );
    }
}
